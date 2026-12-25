//! Removing credentials from URLs, whatever the URL switch says (§12.1,
//! B12's "For the logging slice"): userinfo, the values of credential-like
//! query names (`apikey`, `token`, `passkey`…), passkey-like path segments
//! and fragments. [`scrub_text`] does the same to every URL in a free-text
//! message (the third-party crates' lines), dropping whole query strings,
//! and hides info-hash-like runs.
//!
//! Two stages (X-log-url-redact-2, runner's call): `main`'s rules run as
//! they were (`scrub_floor`, `scrub_text_floor`), and the wider rules in
//! [`wide`] run on the original text beside them. What the wide rules
//! hide is then hidden in stage 1's output too ([`only_more`]), which
//! never shows anything stage 1 hid: nothing `main` hides can show.

/// Which kind of URL a [`crate::Url`] holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// `scheme://host/path?query`.
    Absolute,
    /// A request target, `/path?query`.
    Request,
}

/// What a removed credential shows as.
pub const REDACTED: &str = "[redacted]";

/// Query names whose values are always removed. Matched without case;
/// any name that contains one of [`CREDENTIAL_PARTS`] is removed too.
pub const CREDENTIAL_NAMES: &[&str] = &[
    "apikey",
    "api_key",
    "api-key",
    "key",
    "token",
    "ticket",
    "passkey",
    "pass",
    "password",
    "passwd",
    "pwd",
    "secret",
    "auth",
    "authkey",
    "sid",
    "session",
    "sig",
    "signature",
    "torrent_pass",
    "rsskey",
    "uid",
    "user",
    "username",
    "info_hash",
    "peer_id",
    "pin",
    "otp",
];

/// Parts of a query name that make it a credential (`x-api-key`,
/// `access_token`, `client_secret`…).
pub const CREDENTIAL_PARTS: &[&str] = &[
    "key",
    "token",
    "pass",
    "secret",
    "auth",
    "sess",
    "sig",
    "credential",
    "jwt",
    "pw",
    "cookie",
];

/// More parts that make a name a credential's. The levels read them in a
/// pass of their own ([`with_more_parts`]), merged with [`only_more`], so a
/// line hides all the levels with [`CREDENTIAL_PARTS`] alone hide, and more.
const MORE_PARTS: &[&str] = &["clearance", "csrf", "xsrf"];

thread_local! {
    /// Whether the pass with [`MORE_PARTS`] is under way.
    static MORE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `f`, with [`MORE_PARTS`] counted as a credential's.
fn with_more_parts<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            MORE.with(|m| m.set(self.0));
        }
    }
    let _reset = Reset(MORE.with(|m| m.replace(true)));
    f()
}

/// Whether `lower` holds one of the parts that make a name a credential's
/// in the pass under way.
fn credential_part(lower: &str) -> bool {
    CREDENTIAL_PARTS.iter().any(|p| lower.contains(p)) || more_part(lower)
}

/// Whether the pass with [`MORE_PARTS`] is under way and `name` holds one of
/// them, in any case.
fn more_part(name: &str) -> bool {
    MORE.with(|m| m.get())
        && MORE_PARTS
            .iter()
            .any(|p| find_ci_bytes(name.as_bytes(), p.as_bytes()).is_some())
}

thread_local! {
    /// Whether the pass that reads a tagged word as a name too is under way.
    static TAGGED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `f`, with a tagged word read as a credential's name too where
/// [`tagged_name`] says it is one.
fn with_tagged_names<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            TAGGED.with(|m| m.set(self.0));
        }
    }
    let _reset = Reset(TAGGED.with(|m| m.replace(true)));
    f()
}

/// Whether the pass of [`with_tagged_names`] is under way and `word` is a
/// name in it.
fn tagged_pass_name(word: &str) -> bool {
    TAGGED.with(|m| m.get()) && tagged_name(word)
}

/// Whether `text` holds a key's or a token's tag that starts a name by
/// [`tagged_name`], or runs on into a character the levels may read
/// through.
fn has_tagged_name(text: &str) -> bool {
    let b = text.as_bytes();
    let mut from = 0;
    while let Some(k) = b[from..]
        .windows(4)
        .position(|w| w == b"lsk_" || w == b"lsf_")
    {
        let at = from + k;
        let end = (at..b.len()).find(|&j| !name_char(b[j])).unwrap_or(b.len());
        let runs_on = b
            .get(end)
            .is_some_and(|&c| matches!(c, b'%' | b'&' | b'\\') || !(0x20..0x7f).contains(&c));
        if runs_on || tagged_name(&text[at..end]) {
            return true;
        }
        from = end.max(at + 1);
    }
    false
}

/// Whether `word`, a word that starts with a key's or a token's tag, also
/// reads as a credential's name: a part of it after the tag, between `_`
/// and `-`, is one of [`CREDENTIAL_NAMES`] or [`CREDENTIAL_PARTS`], in any
/// case. A word shaped like a whole key or token reads only its public
/// part, so its random part never makes it a name.
fn tagged_name(word: &str) -> bool {
    if !(word.starts_with("lsk_") || word.starts_with("lsf_")) {
        return false;
    }
    let rest = &word[4..];
    let rest = match minted_shape(word) {
        true => &rest[..8],
        false => rest,
    };
    // Each part's start: the first byte, and each byte after `_` or `-`.
    // A name matches from a start up to the rest's end or a `_` or `-`,
    // so names holding `_` match too.
    let r = rest.as_bytes();
    std::iter::once(0)
        .chain(
            (0..r.len())
                .filter(|&k| matches!(r[k], b'_' | b'-'))
                .map(|k| k + 1),
        )
        .any(|s| {
            CREDENTIAL_PARTS.iter().chain(CREDENTIAL_NAMES).any(|p| {
                r[s..]
                    .get(..p.len())
                    .is_some_and(|h| h.eq_ignore_ascii_case(p.as_bytes()))
                    && r.get(s + p.len()).is_none_or(|c| matches!(c, b'_' | b'-'))
            })
        })
}

/// Whether `word` has the shape of a whole key or token: the tag, eight
/// letters or digits, `_`, and 43 characters of base64url.
fn minted_shape(word: &str) -> bool {
    let b = word.as_bytes();
    b.len() == 56
        && b[4..12].iter().all(u8::is_ascii_alphanumeric)
        && b[12] == b'_'
        && b[13..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn credential(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    CREDENTIAL_NAMES.contains(&lower.as_str()) || credential_part(&lower) || tagged_pass_name(name)
}

/// A path segment that looks like a passkey or an info hash: 16 or more
/// characters of letters, digits, `-` and `_`, with at least one digit.
fn passkey_like(segment: &str) -> bool {
    segment.len() >= 16
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && segment.bytes().any(|b| b.is_ascii_digit())
}

/// `segment` with each passkey-like run (letters, digits, `-` and `_`,
/// between any other characters) removed: `/dl/<passkey>.torrent` keeps
/// `.torrent`, and `[<passkey>&` keeps `[` and `&`.
fn redact_runs(segment: &str) -> String {
    if passkey_like(segment) {
        return REDACTED.to_string();
    }
    let mut out = String::with_capacity(segment.len());
    let mut run = String::new();
    for c in segment.chars() {
        if !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
            out.push_str(if passkey_like(&run) { REDACTED } else { &run });
            run.clear();
            out.push(c);
        } else {
            run.push(c);
        }
    }
    out.push_str(if passkey_like(&run) { REDACTED } else { &run });
    out
}

/// Stage 1 of [`scrub`]: `main`'s rules, unchanged (X-log-url-redact-2).
fn scrub_floor(url: &str, form: Form) -> String {
    scrub_with(url, form, false)
}

fn scrub_with(url: &str, form: Form, drop_query: bool) -> String {
    // An absolute-form request target (`GET http://u:p@host/ HTTP/1.1`,
    // as a proxy gets) has an authority, userinfo included.
    let form = match form {
        Form::Request
            if url
                .find("://")
                .is_some_and(|i| !url[..i].contains(['/', '?', '#'])) =>
        {
            Form::Absolute
        }
        f => f,
    };
    // A network-path reference (`//u:p@host/x`) has an authority too.
    if form == Form::Request && url.starts_with("//") {
        let scrubbed = scrub_with(&format!("x:{url}"), Form::Absolute, drop_query);
        return scrubbed["x:".len()..].to_string();
    }
    // A magnet link is all torrent: never shown.
    if url
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("magnet:"))
    {
        return format!("magnet:{REDACTED}");
    }
    let mut out = String::with_capacity(url.len());
    // The authority, userinfo included, comes off the raw URL first: a
    // password may hold `#` or `?` (`http://u:p#w@host/`).
    let rest = match form {
        Form::Absolute => match url.split_once("://") {
            Some((scheme, rest)) => {
                // Free text's scheme may be the tail of what came before
                // (`/dl/<passkey>.torrent://`): a real one is never
                // passkey-like.
                out.push_str(&redact_runs(scheme));
                out.push_str("://");
                let (at, end) = userinfo(rest);
                let (authority, rest) = rest.split_at(end);
                // An `@` after the authority may end a raw password that
                // holds `@` and `/` (`http://u:@<secret>/@h/`, `…/<secret>?
                // @h/`): the host may be part of it, so nothing more is
                // shown.
                if rest.contains('@') {
                    out.push_str(REDACTED);
                    return out;
                }
                let authority = match at {
                    // With a `/`, `?` or `#` before that `@`, what follows
                    // may not be the host (`https://u:pa/ss@host/x`, or
                    // `https://registry.example/@scope/pkg`): nothing more
                    // is shown rather than something misleading.
                    Some(at) if authority[..at].contains(['/', '?', '#']) => {
                        out.push_str(REDACTED);
                        return out;
                    }
                    Some(at) => {
                        out.push_str(REDACTED);
                        out.push('@');
                        &authority[at + 1..]
                    }
                    None => authority,
                };
                // A host with its query or fragment and no path.
                let host_end = authority.find(['?', '#']).unwrap_or(authority.len());
                // A `:` with no port number after it, and no `@` found,
                // is a password whose `@` wasn't found (`u:<secret>/x`).
                if at.is_none() {
                    let h = &authority[..host_end];
                    if !h.starts_with('[')
                        && h.rsplit_once(':').is_some_and(|(_, port)| {
                            port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit())
                        })
                    {
                        out.push_str(REDACTED);
                        return out;
                    }
                }
                // Free text's host may be a path segment of what came
                // before (`/https://<passkey>/announce`, `@passkey=<k>`): a
                // real host label is never passkey-like or `name=value`.
                out.push_str(&redact_runs(&redact_secrets(&authority[..host_end])));
                if host_end < authority.len() {
                    // `host?query`: the query is the rest's start.
                    let mut joined = authority[host_end..].to_string();
                    joined.push_str(rest);
                    return finish(out, &joined, drop_query);
                }
                rest
            }
            None => url,
        },
        Form::Request => url,
    };
    finish(out, rest, drop_query)
}

/// A query value holding a URL, raw or form-encoded (`https://…`,
/// `https%3A%2F%2F…`, `https%3A//…`), whose userinfo would otherwise stay.
fn holds_url(value: &str) -> bool {
    value.contains("://")
        || [b"%3a%2f%2f".as_slice(), b"%3a//"]
            .iter()
            .any(|n| find_ci_bytes(value.as_bytes(), n).is_some())
}

/// `rest` (a path, query and fragment) appended to `out`, scrubbed.
fn finish(mut out: String, rest: &str, drop_query: bool) -> String {
    let rest = rest.split('#').next().unwrap_or(rest);
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    // An `@` in the path, after the authority came off, may be a URL's
    // userinfo that an earlier `@` hid (`http://a@h/r/http://u:p@h2/`, or
    // `://@http://u:p@h/` in free text): the path goes whole, its query
    // too, as the authority rules hide an `@` in a path: never too little.
    if path.contains('@') {
        if path.starts_with('/') {
            out.push('/');
        }
        out.push_str(REDACTED);
        return out;
    }
    for (i, segment) in path.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        // `name=value` credentials too (`/dl/passkey=<k>`).
        out.push_str(&redact_runs(&redact_secrets(segment)));
    }
    if let Some(query) = query {
        if drop_query {
            return out;
        }
        out.push('?');
        // `&` and the older `;` both separate pairs; each keeps its own.
        let mut rest = query;
        while !rest.is_empty() {
            let end = rest.find(['&', ';']).unwrap_or(rest.len());
            let pair = &rest[..end];
            match pair.split_once('=') {
                // A credential's value, or a URL in a value (`?u=https://
                // u:p@h/`), whose userinfo would otherwise stay.
                Some((name, value)) if credential(name) || holds_url(value) => {
                    out.push_str(name);
                    out.push('=');
                    out.push_str(REDACTED);
                }
                Some((name, value)) => {
                    out.push_str(name);
                    out.push('=');
                    out.push_str(&redact_runs(value));
                }
                // A URL in a pair with no `=` (`?a&https://u:p@h/`).
                None if holds_url(pair) => out.push_str(REDACTED),
                None => out.push_str(&redact_runs(pair)),
            }
            out.push_str(&rest[end..(end + 1).min(rest.len())]);
            rest = &rest[(end + 1).min(rest.len())..];
        }
    }
    out
}

/// Where an authority's userinfo ends and the authority itself ends, in
/// what follows `scheme://`. The userinfo runs to the last `@` before the
/// first `/` after an `@`, so a raw password holding `/` goes too; an `@`
/// in a path hides the host with it: never too little.
fn userinfo(rest: &str) -> (Option<usize>, usize) {
    match rest.find('@') {
        Some(first) => {
            let end = rest[first..].find('/').map_or(rest.len(), |j| first + j);
            (rest[..end].rfind('@'), end)
        }
        None => (None, rest.find('/').unwrap_or(rest.len())),
    }
}

/// Where a URL in free text can't go on, whatever comes before.
fn hard_stop(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '<' | '>' | '`')
}

fn url_char(c: char) -> bool {
    !c.is_whitespace() && !matches!(c, '"' | '\'' | '<' | '>' | '`' | ')' | ']' | '}' | ',')
}

/// How far past `scheme://` free text is searched for the userinfo's `@`
/// (B-log1b): a raw password may hold a space, `"`, `<`, `>` or a
/// backtick, so the `@` may lie past a hard stop. The bound keeps
/// [`scrub_text`] linear.
pub const USERINFO_LOOKAHEAD: usize = 512;

/// The next match of `needle` at or after `from`, remembered so each
/// byte is searched once however many times it's asked.
struct Next {
    needle: &'static str,
    ci: bool,
    at: Option<usize>,
    searched: usize,
}

impl Next {
    fn new(needle: &'static str, ci: bool) -> Next {
        Next {
            needle,
            ci,
            at: None,
            searched: 0,
        }
    }

    fn from(&mut self, text: &str, from: usize) -> Option<usize> {
        if self.at.is_some_and(|at| at >= from) {
            return self.at;
        }
        if self.at.is_none() && self.searched > from {
            // Searched past `from` already and found nothing.
            return None;
        }
        let hay = &text.as_bytes()[from..];
        let found = match self.ci {
            true => find_ci_bytes(hay, self.needle.as_bytes()),
            false => text[from..].find(self.needle),
        };
        self.at = found.map(|j| from + j);
        self.searched = text.len();
        self.at
    }
}

/// Stage 1 of [`scrub_text`]: `main`'s rules, unchanged (X-log-url-redact-2).
///
/// `text` with every URL in it scrubbed and its query string dropped,
/// and every run that looks like an info hash or a session secret (32 or
/// more hex digits, or 32 base32 characters) hidden. For lines the code
/// didn't type: the third-party crates' and the not-yet-converted ones.
///
/// One forward pass: each needle's next match is remembered, and the
/// userinfo's look-ahead is bounded, so a line of `a://` or `magnet:`
/// repeats costs time in proportion to its length.
fn scrub_text_floor(text: &str) -> String {
    let debug = scrub_debug_forms(text);
    let text: &str = &debug;
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    let mut scheme = Next::new("://", false);
    let mut magnet = Next::new("magnet:", true);
    while pos < text.len() {
        let Some(i) = [scheme.from(text, pos), magnet.from(text, pos)]
            .into_iter()
            .flatten()
            .min()
        else {
            break;
        };
        let rest = &text[pos..];
        let i = i - pos;
        // Back up over the scheme.
        let start = if rest[i..].starts_with("://") {
            rest[..i]
                .char_indices()
                .rev()
                .take_while(|&(_, c)| scheme_char(c))
                .last()
                .map_or(i, |(j, _)| j)
        } else {
            i
        };
        let mut from = i;
        // Where the next `://` starts in `rest`, if there's one after this
        // URL's own.
        let mut nested = None;
        if rest[i..].starts_with("://") {
            nested = scheme.from(text, pos + i + 3).map(|n| n - pos);
            let next = nested.unwrap_or(rest.len()) - (i + 3);
            let at = userinfo_in_text(&rest[i + 3..], next);
            if let Some(at) = at {
                from = i + 3 + at + 1;
            }
        }
        // An IPv6 literal host (`http://[::1]:6969/…`): its `]` doesn't end
        // the URL.
        let mut scan = from;
        let host = if from == i { i + 3 } else { from };
        if rest[i..].starts_with("://") {
            let past = past_ipv6(rest, host);
            if past != host {
                scan = past;
            }
        }
        let url_end = |from: usize| {
            rest[from..]
                .char_indices()
                .find(|(_, c)| !url_char(*c))
                .map_or(rest.len(), |(j, _)| from + j)
        };
        // A later `://` before this URL's query or fragment starts a URL of
        // its own, with its own userinfo search (`://@http://u:p@h/`): this
        // one ends where that one's scheme starts. One in the query or
        // fragment stays in this URL, which loses both. With no userinfo
        // found before it, that `://` may be inside a raw password
        // (`http://u:pa/ss://x@h/`): all between the two goes, and the
        // next URL starts at the `://` itself. The first scan stops at
        // that `://`, so a line of them stays linear.
        let end = match nested {
            // A magnet link (B-log1: never shown) ends only at a hard stop,
            // never at a soft end or an IPv6 `]` (`dn=Name,2020`,
            // `tr=udp://[::1]:6969/`). A URL glued to it stays in it, and
            // the magnet runs on to that URL's end, past its userinfo.
            None if !rest[i..].starts_with("://") => {
                let magnet_end = |from: usize| {
                    rest[from..]
                        .char_indices()
                        .find(|(_, c)| hard_stop(*c))
                        .map_or(rest.len(), |(j, _)| from + j)
                };
                let end = magnet_end(scan);
                match scheme.from(text, pos + i).map(|n| n - pos) {
                    // Each `://` it runs over gets its userinfo searched,
                    // and a scan never covers bytes an earlier one did.
                    Some(mut n) if n >= i + 7 && n < end => {
                        let mut end = end;
                        loop {
                            let next = scheme.from(text, pos + n + 3).map(|m| m - pos);
                            let bound = next.unwrap_or(rest.len()) - (n + 3);
                            if let Some(at) = userinfo_in_text(&rest[n + 3..], bound) {
                                let after = n + 3 + at + 1;
                                if after >= end {
                                    end = magnet_end(after);
                                }
                            }
                            match next {
                                Some(m) if m < end => n = m,
                                _ => break end,
                            }
                        }
                    }
                    _ => end,
                }
            }
            None => url_end(scan),
            Some(nested) => match url_end_before(rest, scan, nested) {
                // Ended by a hard stop, or with userinfo or a query before
                // it: as any URL.
                Some(end)
                    if from != i
                        || rest[host..end].contains(['?', '#'])
                        || rest[end..nested].contains(hard_stop) =>
                {
                    end
                }
                // In the query or fragment: this URL runs on over each later
                // `://`, and each still gets its own bounded userinfo
                // search, so a raw space in its password can't end the
                // span early.
                None if rest[host..nested].contains(['?', '#']) => {
                    let mut cur = nested;
                    loop {
                        let next = scheme.from(text, pos + cur + 3).map(|n| n - pos);
                        let bound = next.unwrap_or(rest.len()) - (cur + 3);
                        let scan = userinfo_in_text(&rest[cur + 3..], bound)
                            .map_or(cur + 3, |at| cur + 3 + at + 1);
                        // An IPv6 host's `]` doesn't end it here either.
                        let scan = past_ipv6(rest, scan);
                        match next {
                            Some(n) => match url_end_before(rest, scan, n) {
                                Some(end) => break end,
                                None => cur = n,
                            },
                            None => break url_end(scan),
                        }
                    }
                }
                // No userinfo before it, and nothing but URL characters or a
                // soft end (`)`, `]`, `,`, `'`, `}`) up to it: the next `://`
                // may be inside a raw password (`http://u:pa]://x@h/`). So
                // may it when no `/` lies between the userinfo and it: it's
                // in this URL's authority (`ws://u:?@<secret>://@h/`), and
                // what was read as userinfo or host is never read again as
                // a scheme.
                // And when what would be the next URL's scheme isn't a known
                // one: it may be a password's tail (`u:@/<secret>://@h/`).
                Some(_) | None
                    if from == i
                        || !rest[from..nested].contains('/')
                        || !known_scheme(&rest[scheme_start(rest, scan, nested)..nested]) =>
                {
                    out.push_str(&lead(rest, start, i));
                    out.push_str("://");
                    out.push_str(REDACTED);
                    // A magnet in what's hidden gets its own span (B-log1),
                    // so its tracker URL is never read as the next URL. Only
                    // when no hard stop lies between it and the next `://`:
                    // then its span surely reaches that far, and a password
                    // after it can't print (`u:magnet:?dn=X <secret>@h://`).
                    let stop = magnet
                        .from(text, pos + i + 3)
                        .map(|m| m - pos)
                        .filter(|&m| m < nested && !rest[m..nested].contains(hard_stop))
                        .unwrap_or(nested);
                    pos += stop;
                    continue;
                }
                Some(_) | None => {
                    let scheme_start = scheme_start(rest, scan, nested);
                    // After `=` it's a value (`@passkey=<k>://`): it stays
                    // with this URL, whose host and path rules see the
                    // name, and the next URL has no scheme.
                    match rest[..scheme_start].ends_with('=') {
                        true => nested,
                        false => scheme_start.max(scan),
                    }
                }
            },
        };
        out.push_str(&lead(rest, start, i));
        out.push_str(&scrub_with(&rest[i..end.max(i)], Form::Absolute, true));
        pos += end;
        if end == start {
            // Nothing consumed (a bare "://"): step past it.
            let step = text[pos..]
                .char_indices()
                .nth(1)
                .map_or(text.len() - pos, |(j, _)| j);
            out.push_str(&text[pos..pos + step]);
            pos += step;
        }
    }
    out.push_str(&hide_runs(&redact_secrets(&text[pos..])));
    out
}

/// The text before a URL in `rest`, its scheme (`start..i`) included,
/// scrubbed as plain text: a credential's value glued to `://`
/// (`passkey=<k>://`) would otherwise be taken for a scheme. A scheme
/// that's left whole goes through the passkey rules too.
fn lead(rest: &str, start: usize, i: usize) -> String {
    let lead = hide_runs(&redact_secrets(&rest[..i]));
    let scheme = &rest[start..i];
    match lead.strip_suffix(scheme) {
        Some(before) if !scheme.is_empty() => format!("{before}{}", redact_runs(scheme)),
        _ => lead,
    }
}

/// Past an IPv6 literal host at `host` in `rest` (`[::1]`, hex digits,
/// `:`, `.` and a zone's `%` up to the `]`), or `host` if there's none:
/// its `]` doesn't end the URL.
fn past_ipv6(rest: &str, host: usize) -> usize {
    if !rest[host..].starts_with('[') {
        return host;
    }
    let mut bound = rest.len().min(host + 64);
    while !rest.is_char_boundary(bound) {
        bound -= 1;
    }
    let literal = &rest[host + 1..bound];
    match literal
        .find(|c: char| !(c.is_ascii_hexdigit() || matches!(c, ':' | '.' | '%')))
        .filter(|&k| literal[k..].starts_with(']'))
    {
        Some(close) => host + 1 + close + 1,
        None => host,
    }
}

/// Schemes a URL nested in another's path is split off at; any other
/// run before a nested `://` may be the tail of a raw password, so it's
/// hidden with what comes before it.
const KNOWN_SCHEMES: &[&str] = &[
    "http", "https", "ws", "wss", "udp", "tcp", "ftp", "ftps", "sftp", "socks4", "socks4a",
    "socks5", "socks5h", "file",
];

fn known_scheme(scheme: &str) -> bool {
    KNOWN_SCHEMES.iter().any(|k| k.eq_ignore_ascii_case(scheme))
}

/// Where the scheme before the `://` at `nested` starts, backing no
/// further than `scan`.
fn scheme_start(rest: &str, scan: usize, nested: usize) -> usize {
    rest[..nested]
        .char_indices()
        .rev()
        .take_while(|&(j, c)| j >= scan && scheme_char(c))
        .last()
        .map_or(nested, |(j, _)| j)
}

/// A scheme's characters, and `_`: a passkey glued to a scheme
/// (`/dl/<pass_key>http://`) is backed over whole, so the passkey rules
/// see all of it.
fn scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.' | '_')
}

/// Where a URL starting at `scan` in `rest` ends, if it ends before
/// `limit` (the next `://`); `None` if it runs on to `limit`.
fn url_end_before(rest: &str, scan: usize, limit: usize) -> Option<usize> {
    if scan >= limit {
        return None;
    }
    rest[scan..limit]
        .char_indices()
        .find(|(_, c)| !url_char(*c))
        .map(|(j, _)| scan + j)
}

/// Where the userinfo's `@` is in what follows `scheme://` in free text,
/// if there is one. `next` is where the next `://` starts in `after` (or
/// its length): no search goes past it, so each byte is searched for one
/// URL only. Two rules, the wider wins ("never too little"):
/// - up to a hard stop, the URL rules' [`userinfo`] (a raw `,`, `'` or
///   `)` stays inside the password, however long, and a `/` before the
///   `@` makes the URL ambiguous, so it's hidden whole);
/// - within [`USERINFO_LOOKAHEAD`] bytes on the same line, the last `@`
///   before any `/`, so a raw space, `"`, `<`, `>` or backtick in a
///   password goes too. `see https://a.example and me@x` loses `a.example
///   and me` with it: over-redaction is accepted.
fn userinfo_in_text(after: &str, next: usize) -> Option<usize> {
    let after = &after[..next];
    let hard = after.find(hard_stop).unwrap_or(after.len());
    let narrow = after[..hard].rfind('@');
    let mut bound = after.len().min(USERINFO_LOOKAHEAD);
    while !after.is_char_boundary(bound) {
        bound -= 1;
    }
    // One scan: the window ends at the first line break, and at the first
    // `/` unless there's userinfo: an `@` before the first hard stop, or a
    // `:` with no port number after it (`u:/p"@h/`). Its password may hold
    // `/` and a hard stop (`u:@/p"@h/`).
    let window = &after[..bound];
    let authority = &after[..after.find(['/', '?', '#']).unwrap_or(after.len()).min(hard)];
    let no_port = !authority.starts_with('[')
        && authority
            .rsplit_once(':')
            .is_some_and(|(_, port)| port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()));
    let ends: &[char] = match (narrow.is_some(), no_port) {
        (true, _) => &[],
        (false, true) => &['\n', '\r'],
        (false, false) => &['/', '\n', '\r'],
    };
    let window = &window[..window.find(ends).unwrap_or(window.len())];
    let wide = window.rfind('@');
    narrow.max(wide)
}

/// The `Debug` forms of `url::Url` (and `reqwest::Url`, the same type)
/// carry their parts as fields with no `://` (`Url { scheme: "https",
/// username: "u", password: Some("p"), …, path: "/ann/<passkey>", query:
/// Some("passkey=k"), fragment: Some("f") }`): the password, username,
/// query and fragment go, and a path keeps only what the URL rules keep.
fn scrub_debug_forms(text: &str) -> std::borrow::Cow<'_, str> {
    // The field, whether its value is an `Option`, whether it's the path.
    const FIELDS: &[(&str, bool, bool)] = &[
        ("password: ", true, false),
        ("username: ", false, false),
        ("query: ", true, false),
        ("fragment: ", true, false),
        ("path: ", false, true),
    ];
    if !text.contains(": Some(") && !text.contains(": \"") {
        return text.into();
    }
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        let at_word = i == 0 || !name_char(b[i - 1]);
        let field = at_word
            .then(|| {
                FIELDS
                    .iter()
                    .find(|(f, ..)| b[i..].starts_with(f.as_bytes()))
            })
            .flatten();
        let Some(&(f, option, path)) = field else {
            i += 1;
            continue;
        };
        // `"…"`, or `Some("…")`, pretty-printed (`{:#?}`) or not.
        let mut from = i + f.len();
        if option {
            if !b[from..].starts_with(b"Some(") {
                i = from;
                continue;
            }
            from = skip_space(b, from + 5);
        }
        if b.get(from) != Some(&b'"') {
            i = from;
            continue;
        }
        let from = from + 1;
        // To the closing quote, past escaped ones (`Debug` escapes them).
        let mut to = from;
        while to < b.len() && b[to] != b'"' {
            to += if b[to] == b'\\' { 2 } else { 1 };
        }
        let value_end = to.min(b.len());
        // A replacement never takes a `://` with it (`username: "http://u:
        // "p@h/`, a raw `"` in a URL's password): the field's rule stops at
        // that URL's scheme, `scheme://` stays, and the rest of the value
        // goes, so the URL rules still find the `@` after the quote.
        let mut to = value_end;
        let mut url = None;
        if let Some(c) = text[from..to].find("://") {
            to = text[from..from + c]
                .char_indices()
                .rev()
                .take_while(|&(_, ch)| scheme_char(ch))
                .last()
                .map_or(from + c, |(j, _)| from + j);
            url = Some(from + c + 3);
        }
        if from < copied {
            // Inside a value already scrubbed (see below).
            i = from;
            continue;
        }
        out.push_str(&text[copied..from]);
        // A stray field that runs over another (`path: "a fragment:
        // Some("f")`) would keep that one's secret: the value is scrubbed
        // whole, and the field inside is read again from its name. Its
        // opening quote is this value's closing one, so its value starts
        // after `to`.
        let field_at = |k: usize| {
            !name_char(b[k - 1])
                && FIELDS
                    .iter()
                    .any(|(f, ..)| b[k..].starts_with(f.as_bytes()))
        };
        let inner = (from..to).find(|&k| field_at(k));
        match path {
            _ if to == from => {}
            // An `@` hides the path, as the URL rules do (`finish`).
            true if text[from..to].contains('@') => out.push_str(REDACTED),
            true => {
                let mut scrubbed = String::new();
                for (k, segment) in text[from..to].split('/').enumerate() {
                    if k > 0 {
                        scrubbed.push('/');
                    }
                    scrubbed.push_str(&redact_runs(&redact_secrets(segment)));
                }
                out.push_str(&scrubbed);
            }
            false => out.push_str(REDACTED),
        }
        if let Some(sep) = url {
            // `[redacted]@` marks it as userinfo, so the URL rules read a
            // password that runs on past the quote, `/` and all.
            let s = &text[to..sep - 3];
            out.push_str(if known_scheme(s) { s } else { REDACTED });
            out.push_str("://");
            out.push_str(REDACTED);
            out.push('@');
        }
        copied = value_end;
        i = inner.unwrap_or(value_end.max(from));
    }
    out.push_str(&text[copied..]);
    out.into()
}

fn token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'~' | b'+' | b'/' | b'=')
}

fn name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// Secrets in free text with no URL around them: Lodestar's own keys and
/// tokens (`lsk_…`, `lsf_…`), `Bearer …`, and the value after a
/// credential-like name and `=` or `:` (`X-Api-Key: …`, `/feed?apikey=…`,
/// `token = …`), quoted or not (`password: "…"`, `{"x-api-key": "…"}`,
/// `token='…'`).
fn redact_secrets(text: &str) -> String {
    let b = text.as_bytes();
    let stop = |from: usize| {
        (from..b.len())
            .find(|&k| {
                b[k].is_ascii_whitespace()
                    || matches!(b[k], b'&' | b';' | b',' | b'"' | b'\'' | b')')
            })
            .unwrap_or(b.len())
    };
    // Byte ranges to replace, in order; every bound is next to ASCII, so
    // each is a char boundary.
    let mut cuts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let at_word = i == 0 || !name_char(b[i - 1]);
        if !at_word || !name_char(b[i]) {
            i += 1;
            continue;
        }
        let name_end = (i..b.len()).find(|&j| !name_char(b[j])).unwrap_or(b.len());
        if b[i..].starts_with(b"lsk_") || b[i..].starts_with(b"lsf_") {
            cuts.push((i, name_end));
            if !more_part(&text[i..name_end]) && !tagged_pass_name(&text[i..name_end]) {
                i = name_end;
                continue;
            }
        }
        let word = &b[i..name_end];
        if word.eq_ignore_ascii_case(b"bearer")
            && b.get(name_end).is_some_and(|c| c.is_ascii_whitespace())
        {
            let start = skip_space(b, name_end);
            let end = (start..b.len())
                .find(|&j| !token_char(b[j]))
                .unwrap_or(b.len());
            if end > start {
                cuts.push((start, end));
            }
            i = end.max(start);
            continue;
        }
        // The name's closing quote (`"x-api-key": …`), then the separator,
        // with any space around it.
        let mut sep = name_end;
        if matches!(b.get(sep), Some(b'"' | b'\'')) {
            sep += 1;
        }
        sep = skip_space(b, sep);
        // `=`, `:`, or a URL-encoded `%3D` / `%3A`.
        let sep_len = match b.get(sep) {
            Some(b'=' | b':') => 1,
            Some(b'%')
                if b.get(sep + 1) == Some(&b'3')
                    && matches!(b.get(sep + 2), Some(b'D' | b'd' | b'A' | b'a')) =>
            {
                3
            }
            _ => 0,
        };
        if sep_len > 0 && credential(&text[i..name_end]) {
            let mut j = skip_space(b, sep + sep_len);
            // A `Debug` form's `Some("…")`: the quoted value inside.
            if b[j..].starts_with(b"Some(")
                && matches!(b.get(skip_space(b, j + 5)), Some(b'"' | b'\''))
            {
                j = skip_space(b, j + 5);
            }
            let (j, end) = match b.get(j) {
                // A quoted value runs to its closing quote, past escaped
                // ones (`"a\"b"`).
                Some(&q @ (b'"' | b'\'')) => {
                    let from = j + 1;
                    let mut to = from;
                    while to < b.len() && b[to] != q {
                        to += if b[to] == b'\\' { 2 } else { 1 };
                    }
                    (from, to.min(b.len()))
                }
                _ => {
                    let mut end = stop(j);
                    // `Authorization: <scheme> <credentials>`, whatever
                    // the scheme (`Bearer`, `Basic`, `token`): both go.
                    let scheme = &b[j..end];
                    let authorization = word.len() >= 13
                        && word[word.len() - 13..].eq_ignore_ascii_case(b"authorization");
                    if (authorization
                        || scheme.eq_ignore_ascii_case(b"bearer")
                        || scheme.eq_ignore_ascii_case(b"basic"))
                        && !scheme.is_empty()
                        && scheme
                            .iter()
                            .all(|c| c.is_ascii_alphanumeric() || *c == b'-')
                        && b.get(end).is_some_and(|c| c.is_ascii_whitespace())
                    {
                        let next = skip_space(b, end);
                        if next < b.len() {
                            end = stop(next);
                        }
                    }
                    (j, end)
                }
            };
            if end > j {
                cuts.push((j, end));
            }
            i = end.max(sep + sep_len);
            continue;
        }
        i = name_end;
    }
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (from, to) in cuts {
        out.push_str(&text[copied..from]);
        out.push_str(REDACTED);
        copied = to;
    }
    out.push_str(&text[copied..]);
    out
}

/// The first index at or after `from` that isn't ASCII whitespace.
fn skip_space(b: &[u8], from: usize) -> usize {
    (from..b.len())
        .find(|&k| !b[k].is_ascii_whitespace())
        .unwrap_or(b.len())
}

fn find_ci_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
}

/// Hides runs of 32+ hex digits and of exactly 32 base32 characters.
fn hide_runs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        let hex = word.len() >= 32 && word.bytes().all(|b| b.is_ascii_hexdigit());
        let base32 = word.len() == 32
            && word
                .bytes()
                .all(|b| b.is_ascii_uppercase() || (b'2'..=b'7').contains(&b));
        if hex || base32 {
            out.push_str(crate::HIDDEN);
        } else {
            out.push_str(word);
        }
        word.clear();
    };
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// `url` without its credentials. Other query values stay. Stage 1's
/// output, with what the wide rules hide hidden in it too.
pub fn scrub(url: &str, form: Form) -> String {
    only_more(&scrub_floor(url, form), &wide::scrub(url, form))
}

/// `text` with every URL in it scrubbed and its query string dropped, and
/// every run that looks like an info hash or a session secret hidden: see
/// [`scrub_text_floor`]. Stage 1's output, with what the wide rules hide
/// hidden in it too.
pub fn scrub_text(text: &str) -> String {
    let plain = plain_line(text);
    let levels = || match plain {
        true => scrub_text_floor(text),
        false => scrub_text_slow(text),
    };
    let mut out = levels();
    // With the more parts too, on a line the levels read that holds one:
    // merged, so the line hides all the first pass did.
    if !plain
        && MORE_PARTS
            .iter()
            .any(|p| find_ci_bytes(text.as_bytes(), p.as_bytes()).is_some())
    {
        out = only_more(&out, &with_more_parts(levels));
    }
    // A further reading, merged the same way.
    if !plain && has_tagged_name(text) {
        out = only_more(&out, &with_tagged_names(levels));
    }
    match named::cut(text) {
        Some(cut) => only_more(&out, &cut),
        None => out,
    }
}

/// [`scrub_text`] without its fast path: stage 1's output, with what the
/// wide rules hide, and then what the credential rules find in their
/// output, hidden in it too.
fn scrub_text_slow(text: &str) -> String {
    scrub_text_slow_with(text, hide_hidden_schemes)
}

/// [`scrub_text_slow`], with `hide` for [`hide_hidden_schemes`] (tests
/// compare it with the identity): the usual reading, with what each level
/// of the strict one ([`wide::strictly`]) hides hidden in it too.
fn scrub_text_slow_with(text: &str, hide: fn(&str) -> String) -> String {
    let mut out = scrub_text_slow_once(text, hide);
    // Each level of the strict reading is merged in on its own: a wider one
    // may read past what a narrower one hid, so neither stands in for the
    // other.
    for level in [1, 2, 3, 4, 5] {
        if wide::needs_strict(text, level) {
            let strict = wide::strictly(level, || scrub_text_slow_once(text, hide));
            out = only_more(&out, &strict);
        }
    }
    // At levels 4 and 5, once more with each OSC blanked out, so a URL
    // inside one isn't read as running on past it. The OSCs' own words are
    // kept.
    for level in [4, 5] {
        if let Some((blanked, taken)) = wide::needs_strict(text, level)
            .then(|| wide::strictly(level, || wide::osc_blanked(text)))
            .flatten()
        {
            let strict = wide::strictly(level, || scrub_text_slow_once(&blanked, hide));
            out = only_more(&out, &format!("{strict} {taken}"));
        }
    }
    out
}

/// One reading of [`scrub_text_slow_with`].
fn scrub_text_slow_once(text: &str, hide: fn(&str) -> String) -> String {
    let (wide, loose) = wide::scrub_text_and_loose(text);
    // Each reading's output with the rest of a URL whose start it hid
    // hidden too ([`hide_hidden_schemes`]): a word it then no longer holds
    // goes from the output, even where the same word shows elsewhere in the
    // line. The readings themselves read the wide output as it was, so a
    // credential's name in it still hides its value.
    let loose = loose.map(|l| hide(&l));
    // A credential's name the first pass leaves at a URL's end, once its
    // query goes (`https://h/pass?x": "<s>"` reads `…/pass": "<s>"`), takes
    // the value after it: the credential rules read the wide output again
    // (X-log-url-redact-4). Each `only_more` only hides more of its first
    // argument, so together they hide all that the first one does.
    let mut out = only_more(
        &only_more(&scrub_text_floor(text), &hide(&wide)),
        &hide(&wide::redact_secrets(&ascii_separators(&wide, false))),
    );
    // The other look-alikes (X-log-url-redact-5), in readings of their own:
    // a look-alike space can end a value that the reading above hid whole
    // (`token＝r\u{200b}<s>`), so that reading stays as it was. The original
    // text is read too: a look-alike space right after a separator
    // (`"password":\u{a0}"<s>"`) is the first pass's whole value, so its
    // output no longer shows the real one. Only when there are any: the wide
    // output's reading only for a look-alike the reading above doesn't map.
    let new = |c: char| look_alike(c, false).is_none() && look_alike(c, true).is_some();
    let wide_needs = (!wide.is_ascii() || wide.contains('\u{b}')) && wide.chars().any(new);
    for read in [wide_needs.then_some(&*wide), Some(text)]
        .into_iter()
        .flatten()
    {
        if let std::borrow::Cow::Owned(ascii) = ascii_separators(read, true) {
            // Runs hidden as the stages hide them, so a word glued to one
            // (`<hash>日本`) is the same word in both.
            let reading = hide_runs(&wide::redact_secrets(&ascii));
            out = only_more(&out, &hide(&reading));
        }
    }
    // The original text read with URL forms rewritten even in a credential's
    // value (see `wide::scrub_text_and_loose`), as one more layer: the wide
    // output keeps such values whole, which hides what splitting one would
    // show (X-log-url-redact-3's security review).
    if let Some(loose) = loose {
        out = only_more(&out, &loose);
    }
    hide(&out)
}

/// What the scrubber writes in place of what it hides.
const MARKERS: [&str; 2] = [REDACTED, crate::HIDDEN];

/// Between a marker and what it hid the start of: whitespace, line breaks
/// included, and a credential's separators.
fn after_marker(c: char) -> bool {
    c.is_whitespace() || matches!(c, ':' | '=' | '"' | '\'')
}

/// Whether `before` ends with a marker ([`MARKERS`]), past any
/// [`after_marker`] characters.
fn ends_hidden(before: &str) -> bool {
    let before = before.trim_end_matches(after_marker);
    MARKERS.iter().any(|m| before.ends_with(m))
}

/// `text` with the rest of every URL whose start is hidden hidden too, to
/// the URL's end (where [`scrub_text_floor`]'s ends, past its userinfo and
/// an IPv6 host):
/// - a `://` with no scheme after a marker ([`MARKERS`]), with only
///   whitespace or a credential's separators between: its scheme was
///   hidden, and without one it is never read as a URL again;
/// - an `@` right after a marker: its userinfo was hidden, and the host
///   and path after it are the same URL's.
///
/// A marker the input itself holds counts too, which only hides more.
/// One forward scan.
fn hide_hidden_schemes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    let mut scheme = Next::new("://", false);
    let mut at_sign = Next::new("]@", false);
    loop {
        let s = scheme.from(text, pos);
        let a = at_sign.from(text, pos);
        // The next candidate and where what it hides starts.
        let (at, host) = match (s, a) {
            (Some(s), Some(a)) if a + 1 < s => (a + 1, a + 2),
            (Some(s), _) => (s, s + 3),
            (None, Some(a)) => (a + 1, a + 2),
            (None, None) => break,
        };
        let hidden = match text[at..].starts_with('@') {
            // Not after a scheme the output still shows (`https://[redacted]@h`
            // keeps its host, as a URL's does).
            true => MARKERS.iter().any(|m| {
                text[..at]
                    .strip_suffix(m)
                    .is_some_and(|b| !b.ends_with(['/', ':']))
            }),
            false => ends_hidden(&text[..at]),
        };
        if !hidden {
            out.push_str(&text[pos..host]);
            pos = host;
            continue;
        }
        let next = scheme.from(text, host).unwrap_or(text.len());
        let scan = match text[at..].starts_with('@') {
            true => host,
            false => userinfo_in_text(&text[host..], next - host).map_or(host, |u| host + u + 1),
        };
        let scan = past_ipv6(text, scan);
        // A marker in it is hidden text, not an end: skipped whole.
        let mut end = scan;
        while let Some(c) = text[end..].chars().next() {
            // A `://` it runs over: an IPv6 host after it doesn't end it
            // either.
            if text[end..].starts_with("://") {
                end = past_ipv6(text, end + 3).max(end + 3);
                continue;
            }
            match MARKERS.iter().find(|m| text[end..].starts_with(*m)) {
                // And a `]` right after one: a bracketed host it hid part of.
                Some(m) => end += m.len() + usize::from(text[end + m.len()..].starts_with(']')),
                None if url_char(c) => end += c.len_utf8(),
                None => break,
            }
        }
        // Already hidden whole (markers and their joins only): left as is.
        let mut rest = &text[host..end];
        while let Some(r) = MARKERS
            .iter()
            .find_map(|m| rest.strip_prefix(m))
            .or_else(|| rest.strip_prefix(['@', ':', '/']))
        {
            rest = r;
        }
        out.push_str(&text[pos..host]);
        match rest.is_empty() {
            true => out.push_str(&text[host..end]),
            false => out.push_str(REDACTED),
        }
        pos = end;
    }
    out.push_str(&text[pos..]);
    out
}

/// What a look-alike of a credential's separator stands for in ASCII, for
/// the credential rules' extra readings only. `all` is false for
/// X-log-url-redact-4's three (`：`, `＝` and the no-break space), and true
/// for every one X-log-url-redact-5 added too:
/// - the colons `：` `︓` `﹕` `∶` `꞉` `︰` `։` `׃` as `:`;
/// - the equals signs `＝` `﹦` `꞊` as `=`;
/// - every other Unicode space (no-break, ideographic, the en and thin
///   spaces…), the vertical tab (no ASCII whitespace to the credential
///   rules) and the zero-width spaces (U+200B, U+2060, U+FEFF) as a space.
///
/// None of them is a word's character, so mapping them keeps the words.
/// The length mark `ː` (U+02D0) is left out: it's a letter, so mapping it
/// would hide every word that holds one, IPA and all.
fn look_alike(c: char, all: bool) -> Option<char> {
    match c {
        '\u{ff1a}' => Some(':'),
        '\u{ff1d}' => Some('='),
        '\u{a0}' => Some(' '),
        _ if !all => None,
        '\u{fe13}' | '\u{fe55}' | '\u{2236}' | '\u{a789}' | '\u{fe30}' | '\u{0589}'
        | '\u{05c3}' => Some(':'),
        '\u{fe66}' | '\u{a78a}' => Some('='),
        '\u{200b}' | '\u{2060}' | '\u{feff}' => Some(' '),
        c if c.is_whitespace() && !c.is_ascii_whitespace() => Some(' '),
        _ => None,
    }
}

/// `text` with each [`look_alike`] written in ASCII.
fn ascii_separators(text: &str, all: bool) -> std::borrow::Cow<'_, str> {
    let maybe = !text.is_ascii() || text.contains('\u{b}');
    if !maybe || !text.chars().any(|c| look_alike(c, all).is_some()) {
        return text.into();
    }
    text.chars()
        .map(|c| look_alike(c, all).unwrap_or(c))
        .collect::<String>()
        .into()
}

/// Whether the wide rules can add nothing to stage 1's output for `text`
/// (X-log-url-redact-3's fast path): it holds none of `:`, `/`, `@`, `%`,
/// `=` and `"`, and no `bearer`, `lsk_` or `lsf_` in any case (the rules
/// match `lsk_` and `lsf_` in one case only: the rest is margin), and no
/// [`look_alike`] of `:` or `=`; nor a reference or backslash escape the
/// third level reads, an 8-bit CSI, `->`, or control sequences or characters
/// a viewer doesn't show that part a keyword. Every wide rule needs one of
/// them to fire (a look-alike space only stands for a space, which makes no
/// cut without one of the others), so on such a line both stages are
/// [`hide_runs`] of the text, every other reading finds no cut, and
/// `only_more` of two equal outputs is that output: the decisions file lists
/// each rule's trigger, and `the_fast_path_matches_both_stages` checks it.
fn plain_line(text: &str) -> bool {
    // What `ascii_separators` maps to a separator: the same table, so the
    // two never part. A look-alike space stays on the fast path (CJK text
    // holds the ideographic one): mapped to a space, it makes no cut.
    if !text.is_ascii()
        && text
            .chars()
            .any(|c| matches!(look_alike(c, true), Some(':' | '=')))
    {
        return false;
    }
    // The 8-bit CSI opens a control sequence the readings take out. Arrows
    // and dashes that aren't ASCII read as `->` at the fourth level.
    if text.contains('\u{9b}')
        || (!text.is_ascii()
            && text
                .chars()
                .any(|c| wide::arrow_like(c) || (wide::dash_like(c) && c != '-')))
    {
        return false;
    }
    let b = text.as_bytes();
    // A control sequence or a character a viewer doesn't show may part a
    // keyword the third level joins.
    if (b.contains(&0x1b)
        || (!text.is_ascii() && (0..b.len()).any(|k| wide::invisible_len(b, k).is_some())))
        && wide::joins_a_keyword(text)
    {
        return false;
    }
    let keyword = |k: usize, w: &[u8]| {
        b.get(k..k + w.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(w))
    };
    !b.iter().enumerate().any(|(k, &c)| match c {
        b':' | b'/' | b'@' | b'%' | b'=' | b'"' => true,
        // A reference or an escape may stand for one of those.
        b'&' | b'\\' => wide::reads_an_escape(b, k),
        b'b' | b'B' => keyword(k, b"bearer"),
        b'l' | b'L' => keyword(k, b"lsk_") || keyword(k, b"lsf_"),
        // An arrow (dashes, any space, `>`), a separator at the fourth level.
        b'-' => b[k + 1..]
            .iter()
            .take(16)
            .find(|&&n| !matches!(n, b'-' | b' ' | b'\t' | 0x80..))
            .is_some_and(|&n| n == b'>'),
        _ => false,
    })
}

/// `floor` with each word in it (a run of letters, digits and `_`) that
/// `wide` doesn't hold hidden: the wide rules hid it. Only text of `floor`
/// is replaced, by [`REDACTED`], so nothing `floor` hid can show again,
/// whatever the wide rules do. A word the wide rules hid that shows
/// elsewhere in their output stays: a secret seldom does.
///
/// For a readable line, hidden words with only punctuation between them
/// (no space, no kept word) go as one: `https://[redacted]`, not
/// `https://[redacted].[redacted]/[redacted]`. That hides only more.
fn only_more(floor: &str, wide: &str) -> String {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let kept: std::collections::HashSet<&str> = wide
        .split(|c: char| !word(c))
        .filter(|w| !w.is_empty())
        .collect();
    // Words and what's between them, in order.
    let mut tokens: Vec<(bool, &str)> = Vec::new();
    let mut run = 0;
    let mut in_word = false;
    for (k, c) in floor.char_indices() {
        if word(c) != in_word && k > run {
            tokens.push((in_word, &floor[run..k]));
            run = k;
        }
        in_word = word(c);
    }
    if run < floor.len() {
        tokens.push((in_word, &floor[run..]));
    }
    // A floor marker (`[redacted]`, `[hidden]`) is a hidden word too.
    let marker = |t: &str| t == "redacted" || t == "hidden";
    let hide = |&(is_word, t): &(bool, &str)| is_word && !marker(t) && !kept.contains(t);
    let mut out = String::with_capacity(floor.len());
    let mut k = 0;
    while k < tokens.len() {
        if !hide(&tokens[k]) {
            out.push_str(tokens[k].1);
            k += 1;
            continue;
        }
        // The group runs on over punctuation and hidden words or markers,
        // and ends at its last hidden word or marker.
        let mut end = k;
        let mut j = k + 1;
        while j < tokens.len() {
            let (is_word, t) = tokens[j];
            if is_word {
                if !(hide(&tokens[j]) || marker(t)) {
                    break;
                }
                end = j;
            } else if t.chars().any(char::is_whitespace) {
                break;
            }
            j += 1;
        }
        // A marker's brackets go with it.
        let open = out.ends_with('[');
        if open {
            out.pop();
        }
        out.push_str(REDACTED);
        k = end + 1;
        if tokens.get(k).is_some_and(|&(_, t)| t.starts_with(']')) && marker(tokens[end].1) {
            out.push_str(&tokens[k].1[1..]);
            k += 1;
        }
    }
    out
}

/// The wider rules (X-log-url-redact-2): the classes #432 left, the review
/// rounds' fixes, read on the original text. [`only_more`] applies what
/// they hide to stage 1's output.
mod wide {
    use super::{CREDENTIAL_NAMES, Form, REDACTED, USERINFO_LOOKAHEAD};

    fn credential(name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        CREDENTIAL_NAMES.contains(&lower.as_str())
            || super::credential_part(&lower)
            || super::tagged_pass_name(name)
    }

    /// A path segment that looks like a passkey or an info hash: 16 or more
    /// characters of letters, digits, `-` and `_`, with at least one digit.
    fn passkey_like(segment: &str) -> bool {
        segment.len() >= 16
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && segment.bytes().any(|b| b.is_ascii_digit())
    }

    /// `segment` with each passkey-like run (letters, digits, `-` and `_`,
    /// between any other characters) removed: `/dl/<passkey>.torrent` keeps
    /// `.torrent`, and `[<passkey>&` keeps `[` and `&`.
    fn redact_runs(segment: &str) -> String {
        if passkey_like(segment) {
            return REDACTED.to_string();
        }
        let mut out = String::with_capacity(segment.len());
        let mut run = String::new();
        for c in segment.chars() {
            if !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
                out.push_str(if passkey_like(&run) { REDACTED } else { &run });
                run.clear();
                out.push(c);
            } else {
                run.push(c);
            }
        }
        out.push_str(if passkey_like(&run) { REDACTED } else { &run });
        out
    }

    /// `url` without its credentials. Other query values stay.
    pub(super) fn scrub(url: &str, form: Form) -> String {
        scrub_with(url, form, false)
    }

    fn scrub_with(url: &str, form: Form, drop_query: bool) -> String {
        // An absolute-form request target (`GET http://u:p@host/ HTTP/1.1`,
        // as a proxy gets) has an authority, userinfo included.
        let form = match form {
            Form::Request
                if url
                    .find("://")
                    .is_some_and(|i| !url[..i].contains(['/', '?', '#'])) =>
            {
                Form::Absolute
            }
            f => f,
        };
        // A network-path reference (`//u:p@host/x`) has an authority too.
        if form == Form::Request && url.starts_with("//") {
            let scrubbed = scrub_with(&format!("x:{url}"), Form::Absolute, drop_query);
            return scrubbed["x:".len()..].to_string();
        }
        // A magnet link is all torrent: never shown, percent-encoded too.
        if starts_magnet(url) {
            return format!("magnet:{REDACTED}");
        }
        // A magnet glued to the authority (`http://[::1]magnet%3A…`, B-log1):
        // the whole authority goes with it, since cutting there would drop what
        // makes the rules below hide it (`https://<secret>,magnet:` lost its
        // `:`; review). One in the path or query is `finish`'s.
        let in_authority = |m: usize| {
            form == Form::Absolute
                && url[..m]
                    .find("://")
                    .is_some_and(|s| !url[s + 3..m].contains(['/', '?', '#']))
        };
        if let Some(m) = magnets().from(url, 1).filter(|&m| in_authority(m)) {
            let s = url[..m].find("://").unwrap_or(0);
            return format!("{}://{REDACTED}", redact_runs(&redact_secrets(&url[..s])));
        }
        let mut out = String::with_capacity(url.len());
        // The authority, userinfo included, comes off the raw URL first: a
        // password may hold `#` or `?` (`http://u:p#w@host/`).
        let rest = match form {
            Form::Absolute => match url.split_once("://") {
                Some((scheme, rest)) => {
                    // Free text's scheme may be the tail of what came before
                    // (`/dl/<passkey>.torrent://`): a real one is never
                    // passkey-like, nor a credential's value (`token:<t>://`).
                    out.push_str(&redact_runs(&redact_secrets(scheme)));
                    out.push_str("://");
                    let (at, end) = userinfo(rest);
                    let (authority, rest) = rest.split_at(end);
                    // An `@` after the authority may end a raw password that
                    // holds `@` and `/` (`http://u:@<secret>/@h/`, `…/<secret>?
                    // @h/`): the host may be part of it, so nothing more is
                    // shown.
                    if rest.contains('@') {
                        out.push_str(REDACTED);
                        return out;
                    }
                    let authority = match at {
                        // With a `/`, `?` or `#` before that `@`, what follows
                        // may not be the host (`https://u:pa/ss@host/x`, or
                        // `https://registry.example/@scope/pkg`): nothing more
                        // is shown rather than something misleading.
                        Some(at) if authority[..at].contains(['/', '?', '#']) => {
                            out.push_str(REDACTED);
                            return out;
                        }
                        Some(at) => {
                            out.push_str(REDACTED);
                            out.push('@');
                            &authority[at + 1..]
                        }
                        None => authority,
                    };
                    // A host with its query or fragment and no path.
                    let host_end = authority.find(['?', '#']).unwrap_or(authority.len());
                    // No host holds a `%` outside an IPv6 literal: it's an
                    // encoded password (`u%3A<secret>%40h`), hidden whole. An
                    // IPv6 literal is one `[…]` and a port number at most.
                    let h = &authority[..host_end];
                    let odd = match h.strip_prefix('[') {
                        Some(inner) => inner.split_once(']').is_none_or(|(literal, port)| {
                            !literal
                                .bytes()
                                .all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.' | b'%'))
                                || !(port.is_empty()
                                    || port
                                        .strip_prefix(':')
                                        .is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit())))
                        }),
                        // Nor any character a host can't hold, nor a port that's
                        // no number (`@token:https:\/\/…`, a credential's value
                        // read as a host; review).
                        None => marks_userinfo(h, false),
                    };
                    if odd {
                        out.push_str(REDACTED);
                        return out;
                    }
                    // A `:` with no port number after it, and no `@` found,
                    // is a password whose `@` wasn't found (`u:<secret>/x`).
                    if at.is_none() {
                        let h = &authority[..host_end];
                        if !h.starts_with('[')
                            && h.rsplit_once(':').is_some_and(|(_, port)| {
                                port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit())
                            })
                        {
                            out.push_str(REDACTED);
                            return out;
                        }
                    }
                    // Free text's host may be a path segment of what came
                    // before (`/https://<passkey>/announce`, `@passkey=<k>`): a
                    // real host label is never passkey-like or `name=value`.
                    out.push_str(&redact_runs(&redact_secrets(&authority[..host_end])));
                    if host_end < authority.len() {
                        // `host?query`: the query is the rest's start.
                        let mut joined = authority[host_end..].to_string();
                        joined.push_str(rest);
                        return finish(out, &joined, drop_query);
                    }
                    rest
                }
                None => url,
            },
            Form::Request => url,
        };
        finish(out, rest, drop_query)
    }

    /// A query value holding a URL, raw or encoded in any mix (`https://…`,
    /// `https%3A%2F%2F…`, `https:%2F%2F…`, `https:\/\/…`), whose userinfo
    /// would otherwise stay, or a magnet link (B-log1).
    fn holds_url(value: &str) -> bool {
        value.contains("://")
            || [b"%3a%2f%2f".as_slice(), b"%3a//"]
                .iter()
                .any(|n| find_ci_bytes(value.as_bytes(), n).is_some())
            || normalize_separators(value, false).contains("://")
            || holds_magnet(value)
    }

    /// `rest` (a path, query and fragment) appended to `out`, scrubbed.
    fn finish(mut out: String, rest: &str, drop_query: bool) -> String {
        let rest = rest.split('#').next().unwrap_or(rest);
        let (path, query) = match rest.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (rest, None),
        };
        let whole_path = path;
        // A magnet in the path (B-log1): it and all after it go, with the run
        // it's glued to (`/<passkey>magnet:`), which the passkey rules would
        // otherwise see only in part.
        let (path, query) = match magnets().from(path, 0) {
            Some(m) => (&path[..glued_run_start(path, m)], None),
            None => (path, query),
        };
        let magnet = path.len() < whole_path.len();
        // An `@` in the path, after the authority came off, may be a URL's
        // userinfo that an earlier `@` hid (`http://a@h/r/http://u:p@h2/`, or
        // `://@http://u:p@h/` in free text): the path goes whole, its query
        // too, as the authority rules hide an `@` in a path: never too little.
        if whole_path.contains('@') {
            if path.starts_with('/') {
                out.push('/');
            }
            out.push_str(REDACTED);
            return out;
        }
        let (scrubbed, cut) = scrub_path(path);
        out.push_str(&scrubbed);
        if cut.is_some() {
            return out;
        }
        if magnet {
            out.push_str("magnet:");
            out.push_str(REDACTED);
            return out;
        }
        if let Some(query) = query {
            if drop_query {
                return out;
            }
            out.push('?');
            // `&` and the older `;` both separate pairs; each keeps its own.
            let mut rest = query;
            while !rest.is_empty() {
                let end = rest.find(['&', ';']).unwrap_or(rest.len());
                let pair = &rest[..end];
                // A magnet in the query (`?uri=magnet:?xt=…&dn=…`, B-log1):
                // its own pairs follow it, so all from it on goes.
                if holds_magnet(pair) {
                    if let Some((name, _)) = pair.split_once('=').filter(|(n, _)| !holds_magnet(n))
                    {
                        out.push_str(name);
                        out.push('=');
                    }
                    out.push_str(REDACTED);
                    return out;
                }
                match pair.split_once('=') {
                    // A credential's value, or a URL in a value (`?u=https://
                    // u:p@h/`), whose userinfo would otherwise stay.
                    Some((name, value)) if credential(name) || holds_url(value) => {
                        out.push_str(name);
                        out.push('=');
                        out.push_str(REDACTED);
                    }
                    Some((name, value)) => {
                        out.push_str(name);
                        out.push('=');
                        out.push_str(&redact_runs(&redact_secrets(value)));
                    }
                    // A URL in a pair with no `=` (`?a&https://u:p@h/`).
                    None if holds_url(pair) => out.push_str(REDACTED),
                    // A credential glued on with `:` or `%3D` (`?passkey%3D<k>`).
                    None => out.push_str(&redact_runs(&redact_secrets(pair))),
                }
                out.push_str(&rest[end..(end + 1).min(rest.len())]);
                rest = &rest[(end + 1).min(rest.len())..];
            }
        }
        out
    }

    /// A path scrubbed segment by segment, `name=value` credentials included
    /// (`/dl/passkey=<k>`), and whether all after some point went: a
    /// credential's value that runs over a `/` (`/token:https:\/\/h\/<s>`)
    /// takes the rest of the path with it.
    fn scrub_path(path: &str) -> (String, Option<usize>) {
        let cut = secret_cuts(path)
            .into_iter()
            .find(|&(a, b)| path[a..b].contains('/'))
            .map(|(a, _)| a);
        let keep = &path[..cut.unwrap_or(path.len())];
        let mut out = String::with_capacity(path.len());
        for (i, segment) in keep.split('/').enumerate() {
            if i > 0 {
                out.push('/');
            }
            out.push_str(&redact_runs(&redact_secrets(segment)));
        }
        if cut.is_some() {
            out.push_str(REDACTED);
        }
        (out, cut)
    }

    /// Where an authority's userinfo ends and the authority itself ends, in
    /// what follows `scheme://`. The userinfo runs to the last `@` before the
    /// first `/` after an `@`, so a raw password holding `/` goes too; an `@`
    /// in a path hides the host with it: never too little.
    fn userinfo(rest: &str) -> (Option<usize>, usize) {
        match rest.find('@') {
            Some(first) => {
                let end = rest[first..].find('/').map_or(rest.len(), |j| first + j);
                (rest[..end].rfind('@'), end)
            }
            None => (None, rest.find('/').unwrap_or(rest.len())),
        }
    }

    /// Where a URL in free text can't go on, whatever comes before.
    fn hard_stop(c: char) -> bool {
        c.is_whitespace() || matches!(c, '"' | '<' | '>' | '`')
    }

    fn url_char(c: char) -> bool {
        !c.is_whitespace() && !matches!(c, '"' | '\'' | '<' | '>' | '`' | ')' | ']' | '}' | ',')
    }

    /// The next match of `needle` at or after `from`, remembered so each
    /// byte is searched once however many times it's asked. The answer is
    /// right for any `from`, in any order: one before the last search's
    /// start searches again (X-log-url-redact-2; a span that ends past a
    /// magnet asks again from the magnet).
    struct Next {
        needle: &'static str,
        ci: bool,
        /// The last search's start, and the first match at or after it.
        base: Option<usize>,
        at: Option<usize>,
    }

    impl Next {
        fn new(needle: &'static str, ci: bool) -> Next {
            Next {
                needle,
                ci,
                base: None,
                at: None,
            }
        }

        fn from(&mut self, text: &str, from: usize) -> Option<usize> {
            if self.base.is_some_and(|base| base <= from) {
                match self.at {
                    Some(at) if at >= from => return Some(at),
                    // Nothing at or after the base, so nothing after `from`.
                    None => return None,
                    Some(_) => {}
                }
            }
            // The needles are ASCII, so a byte search finds only whole
            // characters, from any `from`.
            let hay = text.as_bytes().get(from..).unwrap_or_default();
            let needle = self.needle.as_bytes();
            let found = match self.ci {
                true => find_ci_bytes(hay, needle),
                false => hay.windows(needle.len()).position(|w| w == needle),
            };
            self.base = Some(from);
            self.at = found.map(|j| from + j);
            self.at
        }
    }

    /// The first match of any of up to three needles at or after `from`:
    /// the first `len` of `needles`. A fixed array, so building one never
    /// allocates.
    pub(super) struct AnyOf {
        needles: [Next; 3],
        len: usize,
    }

    impl AnyOf {
        /// One to three needles, each with whether it ignores case.
        pub(super) fn new(needles: &[(&'static str, bool)]) -> AnyOf {
            assert!(
                (1..=3).contains(&needles.len()),
                "AnyOf takes 1 to 3 needles"
            );
            let one = |k: usize| {
                let (needle, ci) = needles[k.min(needles.len() - 1)];
                Next::new(needle, ci)
            };
            AnyOf {
                needles: [one(0), one(1), one(2)],
                len: needles.len().min(3),
            }
        }

        fn from(&mut self, text: &str, from: usize) -> Option<usize> {
            self.needles[..self.len]
                .iter_mut()
                .filter_map(|n| n.from(text, from))
                .min()
        }
    }

    /// The ways a magnet link starts: raw, or percent-encoded once or twice
    /// (`magnet%3A%3Fxt=…`).
    fn magnets() -> AnyOf {
        AnyOf::new(&[
            ("magnet:", true),
            ("magnet%3a", true),
            ("magnet%253a", true),
        ])
    }

    /// A raw magnet link only, as `main` found them (see [`scrub_text_on`]'s
    /// first pass).
    fn raw_magnets() -> AnyOf {
        AnyOf::new(&[("magnet:", true)])
    }

    /// Where the first percent-encoded magnet (`magnet%3A`, `magnet%253A`)
    /// starts in `b`, in one scan.
    fn find_encoded_magnet(b: &[u8]) -> Option<usize> {
        let mut from = 0;
        while let Some(k) = find_ci_bytes(&b[from..], b"magnet%").map(|k| from + k) {
            let rest = &b[k + 7..];
            if [b"3a".as_slice(), b"253a"].iter().any(|e| {
                rest.get(..e.len())
                    .is_some_and(|r| r.eq_ignore_ascii_case(e))
            }) {
                return Some(k);
            }
            from = k + 1;
        }
        None
    }

    /// Whether `s` starts with a magnet link, raw or percent-encoded.
    fn starts_magnet(s: &str) -> bool {
        ["magnet:", "magnet%3a", "magnet%253a"]
            .iter()
            .any(|m| s.get(..m.len()).is_some_and(|p| p.eq_ignore_ascii_case(m)))
    }

    /// Where the run of letters, digits, `-` and `_` that ends at `k` in `s`
    /// starts.
    fn glued_run_start(s: &str, k: usize) -> usize {
        k - s[..k].bytes().rev().take_while(|&b| name_char(b)).count()
    }

    /// Whether `s` holds a magnet link anywhere.
    fn holds_magnet(s: &str) -> bool {
        magnets().from(s, 0).is_some()
    }

    /// Where each `@` is, so the userinfo's look-ahead finds the last one in
    /// its window in constant time, however many `://` it crosses.
    struct Ats(Vec<u32>);

    impl Ats {
        /// `last[k]` is one past the last `@` before `k`, or 0.
        fn new(text: &str) -> Ats {
            if !text.contains('@') || text.len() >= u32::MAX as usize {
                return Ats(Vec::new());
            }
            let mut last = Vec::with_capacity(text.len() + 1);
            let mut seen = 0u32;
            last.push(0);
            for (k, b) in text.bytes().enumerate() {
                if b == b'@' {
                    seen = k as u32 + 1;
                }
                last.push(seen);
            }
            Ats(last)
        }

        /// The last `@` in `from..to`.
        fn last_in(&self, text: &str, from: usize, to: usize) -> Option<usize> {
            if self.0.is_empty() {
                // Built empty: no `@` at all, or text too long to index (then
                // search directly).
                return text
                    .get(from..to)
                    .and_then(|w| w.rfind('@'))
                    .map(|j| from + j);
            }
            let seen = self.0[to.min(self.0.len() - 1)] as usize;
            (seen > from).then(|| seen - 1)
        }
    }

    /// The wide rules' output for `text` ([`scrub_text_on`]), and, when the
    /// original text holds a URL form without `://`, one more reading of it
    /// with that form rewritten even inside a credential's value
    /// (X-log-url-redact-5). A `//` that starts
    /// a credential's value may be a URL's whose password follows a space
    /// (`PW: //u: <secret>@h`): the value ends at that space, and the first
    /// pass has hidden the `//`, so only this reading's URL rules hide the
    /// rest. It's a layer of its own (`scrub_text_slow`), so the rewrite can
    /// only hide more.
    pub(super) fn scrub_text_and_loose(text: &str) -> (String, Option<String>) {
        let debug = scrub_debug_forms(text);
        let loose = match normalize_separators(&debug, false) {
            std::borrow::Cow::Owned(loose) => Some(scrub_pass(&loose, true)),
            std::borrow::Cow::Borrowed(_) => None,
        };
        (scrub_text_on(&debug), loose)
    }

    /// `text`, which the `Debug` rules have read already, with every URL in
    /// it scrubbed and its query string dropped, and every run that looks
    /// like an info hash or a session secret (32 or more hex digits, or 32
    /// base32 characters) hidden. For lines the code didn't type: the
    /// third-party crates' and the not-yet-converted ones.
    ///
    /// One forward pass: each needle's next match is remembered, and the
    /// userinfo's look-ahead is bounded, so a line of `a://` or `magnet:`
    /// repeats costs time in proportion to its length.
    fn scrub_text_on(text: &str) -> String {
        let first = scrub_pass(text, false);
        // What `main` didn't know, URL forms without a raw `://` (`http:%2F%2F`,
        // `http:/`, `//u:p@h`, written with one here) and percent-encoded
        // magnets, is scrubbed in a second pass over the first's output
        // (runner's review). Found in the first pass, a rewritten `://`
        // bounded the URL before it (`ftp://<s>") "h#http%3A%2F%2F@`), and an
        // encoded magnet's span split a value the credential rules hid whole.
        // The second pass can only hide more, since what the first hid is
        // already gone.
        let separated = normalize_separators(&first, true);
        let encoded = [b"magnet%3a".as_slice(), b"magnet%253a"]
            .iter()
            .any(|m| find_ci_bytes(separated.as_bytes(), m).is_some());
        match (separated, encoded) {
            (std::borrow::Cow::Borrowed(_), false) => first,
            (separated, _) => scrub_pass(&separated, true),
        }
    }

    /// One pass of [`scrub_text_on`]'s URL rules over `text`; `encoded` is
    /// whether percent-encoded magnets start a span too.
    fn scrub_pass(text: &str, encoded: bool) -> String {
        let ats = Ats::new(text);
        let whole_cuts = secret_cuts(text);
        let whole = Whole {
            cuts: &whole_cuts,
            at: 0,
        };
        let mut out = String::with_capacity(text.len());
        let mut pos = 0;
        let mut scheme = Next::new("://", false);
        let mut magnet = match encoded {
            true => magnets(),
            false => raw_magnets(),
        };
        // The magnets that extend a URL's span (below).
        let mut in_span = magnets();
        // The first pass's percent-encoded magnets in a run hidden up to the
        // next `://` (below). Its own finder, so each one's searches only
        // move forward and every byte is scanned once.
        let mut in_hidden = magnets();
        // A credential's name that ended the last span (see below).
        let mut carry: Option<String> = None;
        while pos < text.len() {
            let Some(i) = [scheme.from(text, pos), magnet.from(text, pos)]
                .into_iter()
                .flatten()
                .min()
            else {
                break;
            };
            let rest = &text[pos..];
            let i = i - pos;
            let url = rest[i..].starts_with("://");
            // Back up over the scheme.
            let start = match url {
                true => rest[..i]
                    .char_indices()
                    .rev()
                    .take_while(|&(_, c)| scheme_char(c))
                    .last()
                    .map_or(i, |(j, _)| j),
                false => i,
            };
            let mut from = i;
            // Where the next `://` starts in `rest`, if there's one after this
            // URL's own userinfo.
            let mut nested = None;
            // Whether that look-ahead ran over a later `://`.
            let mut crossed = false;
            if url {
                nested = scheme.from(text, pos + i + 3).map(|n| n - pos);
                let next = nested.unwrap_or(rest.len()) - (i + 3);
                if let Some(at) = userinfo_in_text(text, pos + i + 3, next, &ats) {
                    from = i + 3 + at + 1;
                    // A look-ahead that ran over later `://`s: they're in this
                    // URL's userinfo, and the next one is after it.
                    if nested.is_some_and(|n| n < from) {
                        nested = scheme.from(text, pos + from).map(|n| n - pos);
                        crossed = true;
                    }
                }
            }
            // A credential's name in the userinfo whose value runs on past its
            // `@` (`://\nAuthorization: x@<secret>`): what follows the `@` is
            // that value, not a host, so the whole span goes (below).
            // A value can't stop at the `@` (it's no stop character), so one
            // that reaches the userinfo's end runs on past it. The userinfo
            // regions never overlap, so this stays linear.
            let value_in_userinfo = from > i + 3
                && secret_cuts(&rest[i + 3..from])
                    .iter()
                    .any(|&(_, b)| i + 3 + b >= from);
            // An IPv6 literal host (`http://[::1]:6969/…`): its `]` doesn't end
            // the URL.
            let mut scan = from;
            let host = if from == i { i + 3 } else { from };
            if url {
                let past = past_ipv6(rest, host);
                if past != host {
                    // With a later `://`, an extra `]` after the literal still
                    // ends the scan, as on `main`: past it, a `?` would choose a
                    // different arm below (`s3://[::1]]?'<s>ws://`; review).
                    scan = match nested {
                        Some(_) => {
                            past - rest[..past]
                                .bytes()
                                .rev()
                                .take_while(|&b| b == b']')
                                .count()
                                + 1
                        }
                        None => past,
                    };
                }
            }
            let url_end = |from: usize| {
                rest[from..]
                    .char_indices()
                    .find(|(_, c)| !url_char(*c))
                    .map_or(rest.len(), |(j, _)| from + j)
            };
            // A later `://` before this URL's query or fragment starts a URL of
            // its own, with its own userinfo search (`://@http://u:p@h/`): this
            // one ends where that one's scheme starts. One in the query or
            // fragment stays in this URL, which loses both. With no userinfo
            // found before it, that `://` may be inside a raw password
            // (`http://u:pa/ss://x@h/`): all between the two goes, and the
            // next URL starts at the `://` itself. The first scan stops at
            // that `://`, so a line of them stays linear.
            let end = match nested {
                // A magnet link (B-log1: never shown); see `magnet_span`.
                _ if !url => magnet_span(text, pos, i, &mut scheme, &ats),
                None => url_end(scan),
                Some(nested) => match url_end_before(rest, scan, nested) {
                    // Ended by a hard stop, or with userinfo or a query before
                    // it: as any URL.
                    Some(end)
                        if from != i
                            || rest[host..end].contains(['?', '#'])
                            || rest[end..nested].contains(hard_stop) =>
                    {
                        end
                    }
                    // In the query or fragment: this URL runs on over each later
                    // `://`, and each still gets its own userinfo search, so a
                    // raw space in its password can't end the span early.
                    None if rest[host..nested].contains(['?', '#']) => {
                        let mut cur = nested;
                        // The furthest any of those userinfo searches reached.
                        let mut reach = 0;
                        loop {
                            let next = scheme.from(text, pos + cur + 3).map(|n| n - pos);
                            let bound = next.unwrap_or(rest.len()) - (cur + 3);
                            let scan = userinfo_in_text(text, pos + cur + 3, bound, &ats)
                                .map_or(cur + 3, |at| cur + 3 + at + 1);
                            // An IPv6 host's `]` doesn't end it here either.
                            reach = reach.max(past_ipv6(rest, scan));
                            match next {
                                Some(n) => match url_end_before(rest, reach, n) {
                                    Some(end) => break end,
                                    None => cur = n,
                                },
                                None => break url_end(reach),
                            }
                        }
                    }
                    // No userinfo before it, and nothing but URL characters or a
                    // soft end (`)`, `]`, `,`, `'`, `}`) up to it: the next `://`
                    // may be inside a raw password (`http://u:pa]://x@h/`). So
                    // may it when no `/` lies between the userinfo and it: it's
                    // in this URL's authority (`ws://u:?@<secret>://@h/`), and
                    // what was read as userinfo or host is never read again as
                    // a scheme.
                    // And when what would be the next URL's scheme isn't a known
                    // one: it may be a password's tail (`u:@/<secret>://@h/`).
                    Some(_) | None
                        if from == i
                            || !rest[from..nested].contains('/')
                            || !known_scheme(&rest[scheme_start(rest, scan, nested)..nested]) =>
                    {
                        out.push_str(&lead(rest, start, i, carry.take(), whole.at(pos)));
                        out.push_str("://");
                        out.push_str(REDACTED);
                        // A magnet in what's hidden gets its own span (B-log1),
                        // so its tracker URL is never read as the next URL. Only
                        // when no hard stop lies between it and the next `://`:
                        // then its span surely reaches that far, and a password
                        // after it can't print (`u:magnet:?dn=X <secret>@h://`).
                        // The last magnet before it, not the first (runner's
                        // review: `#magnet:?dn=A B magnet:?xt=a&dn=x@redis://`).
                        let last = |finder: &mut AnyOf| {
                            let mut last = None;
                            let mut m = finder.from(text, pos + i + 3).map(|m| m - pos);
                            while let Some(at) = m.filter(|&at| at < nested) {
                                last = Some(at);
                                m = finder.from(text, pos + at + 1).map(|m| m - pos);
                            }
                            last.filter(|&m| !rest[m..nested].contains(hard_stop))
                        };
                        // The first pass scrubs no percent-encoded magnet and
                        // the second sees only what the first left, so with no
                        // raw one to stop at, an encoded one in the run goes
                        // with it, to the magnet's end: its tracker URL with
                        // it (`://magnet%3A…&tr=udp://h/` kept `://h/`,
                        // X-log-url-scrub-prop). A raw one keeps priority, as
                        // its own span reads its display name.
                        let stop = match last(&mut magnet) {
                            Some(m) => m,
                            None if !encoded => match last(&mut in_hidden) {
                                Some(m) => magnet_span(text, pos, m, &mut scheme, &ats).max(nested),
                                None => nested,
                            },
                            None => nested,
                        };
                        // After a look-ahead that ran over a `://`, the next URL
                        // goes too, to its first hard stop: what the look-ahead
                        // took may be its password (`://#://@=://<secret>`).
                        let stop = match crossed && stop == nested {
                            true => {
                                nested
                                    + rest[nested..]
                                        .find(hard_stop)
                                        .unwrap_or(rest.len() - nested)
                            }
                            false => stop,
                        };
                        carry = Some(rest[start..stop].to_string());
                        pos += stop;
                        continue;
                    }
                    Some(_) | None => {
                        let scheme_start = scheme_start(rest, scan, nested);
                        // After `=` (or `:`, `%3D`) it's a value
                        // (`@passkey=<k>://`): it stays with this URL, whose
                        // host and path rules see the name, and the next URL
                        // has no scheme.
                        let before = &rest[..scheme_start];
                        let value = before.ends_with(['=', ':'])
                            || before
                                .get(before.len().saturating_sub(3)..)
                                .is_some_and(|s| s.eq_ignore_ascii_case("%3d"));
                        match value {
                            true => nested,
                            false => scheme_start.max(scan),
                        }
                    }
                },
            };
            // A magnet in this URL's span (`/add?uri=magnet:?xt=…&dn=Name,2020`)
            // ends only where the magnet does (B-log1), never at this URL's
            // soft end.
            // After a look-ahead that ran over a later `://`, the span runs at
            // least to the first hard stop after its userinfo: the URLs it ran
            // over may hold the password, and what's glued after them may be
            // its rest (`x://#éx://(udp://@h%3A//Some(ws://<s>`; review).
            let end = match url && crossed {
                true => end.max(from + rest[from..].find(hard_stop).unwrap_or(rest.len() - from)),
                false => end,
            };
            // Each magnet in it counts, not only the first: one after the
            // userinfo may run further than one inside it (review). One inside
            // another's span is that one's, so each byte is scanned once.
            let mut end = end;
            // Encoded ones count in either pass: a span only grows here, and
            // the second pass would no longer see one the first hid in a URL
            // (`://magnet%3A?…&dn=A'<s>`).
            let mut m = in_span.from(text, pos + i).map(|m| m - pos);
            while let Some(at) = m.filter(|&at| url && at < end) {
                let span = magnet_span(text, pos, at, &mut scheme, &ats);
                end = end.max(span);
                m = in_span.from(text, pos + span.max(at + 1)).map(|m| m - pos);
            }
            // In the strict reading, whether a credential's value starts where
            // this URL does: a name and separator that the last span or the
            // text since it ended on, a query that went with the last span
            // included. Read over the carry and the text since the last span
            // only, each read once, so a line of URLs stays linear. Then the
            // whole URL is that value.
            let value_here = url && strict() && {
                let carried = carry.as_deref().unwrap_or("");
                let lead_text = &rest[..i];
                let glue = match (carried.bytes().last(), lead_text.bytes().next()) {
                    (Some(a), Some(b)) if name_char(a) && name_char(b) => " ",
                    _ => "",
                };
                // The URL's own `://` too: its `:` may be the name's
                // separator.
                let probe = format!("{carried}{glue}{lead_text}://x");
                let at = probe.len() - 1;
                secret_cuts(&probe).iter().any(|&(a, b)| a <= at && at < b)
            };
            out.push_str(&lead(rest, start, i, carry.take(), whole.at(pos)));
            match value_in_userinfo || value_here {
                true => {
                    out.push_str("://");
                    out.push_str(REDACTED);
                }
                false => out.push_str(&scrub_with(&rest[i..end.max(i)], Form::Absolute, true)),
            }
            // A span that ends on a credential's name (`&tr=Authorization:`,
            // `/token=`, `@Bearer`) leaves its value after the span: the text
            // after it is read with that name before it, so the plain-text
            // rules still hide the value (review). The span itself is scrubbed
            // whole as before, since the name may be glued to a passkey
            // (`/<passkey>Authorization:`).
            carry = Some(rest[start..end.max(start)].to_string());
            pos += end;
            if end == start {
                // Nothing consumed (a bare "://"): step past it.
                let step = text[pos..]
                    .char_indices()
                    .nth(1)
                    .map_or(text.len() - pos, |(j, _)| j);
                out.push_str(&text[pos..pos + step]);
                pos += step;
            }
        }
        out.push_str(&plain(&text[pos..], carry.take(), whole.at(pos)));
        out
    }

    /// `text` scrubbed as plain text. `carry` is the span just before it
    /// (review): a credential's name in it, or a value that started in it
    /// (`…&tr=Authorization: <s>`, `https://h/&Basic @key\n:<s>`), still has
    /// its value hidden in `text`. Every cut `text` has on its own is kept, so
    /// nothing shows that it hid alone.
    fn plain(text: &str, carry: Option<String>, whole: Whole<'_>) -> String {
        let own = secret_cuts(text);
        let mut cuts = own.clone();
        // The whole text's cuts that cross this region (runner's review): a
        // value that started before it (`token: "a magnet%3A… <s>"`, whose
        // quote opened before the magnet's span) still goes here.
        cuts.extend(whole.within(text.len()));
        if let Some(carry) = carry {
            // Never glue a name across the seam: `x` and `user=` stay apart.
            let glue = match (carry.bytes().last(), text.bytes().next()) {
                (Some(a), Some(b)) if name_char(a) && name_char(b) => " ",
                _ => "",
            };
            let seam = carry.len() + glue.len();
            let joined = format!("{carry}{glue}{text}");
            cuts.extend(
                secret_cuts(&joined)
                    .into_iter()
                    .filter(|&(_, b)| b > seam)
                    .map(|(a, b)| (a.max(seam) - seam, b - seam)),
            );
        }
        cuts.sort_unstable();
        // A cut that holds a percent-encoded magnet's start runs to that
        // magnet's end: the first pass hides it as a value, and the second,
        // which knows encoded magnets, would no longer see it
        // (`pW:magnet%3A?xt=…&dn=<s>`).
        // Each magnet's end is searched once: a cut that starts before the
        // furthest end found takes it (runner's review: `token=magnet%3A&dn=`
        // repeated was quadratic).
        let mut reach = 0;
        for (a, b) in &mut cuts {
            if *a < reach {
                *b = (*b).max(reach);
                continue;
            }
            if let Some(m) = find_encoded_magnet(&text.as_bytes()[*a..*b]) {
                reach = magnet_end(text, *a + m);
                *b = (*b).max(reach);
            }
        }
        let mut out = String::with_capacity(text.len());
        let mut copied = 0;
        for (from, to) in cuts {
            if to <= copied {
                continue;
            }
            let from = from.max(copied);
            if from > copied || copied == 0 && from == 0 {
                out.push_str(&text[copied..from]);
                out.push_str(REDACTED);
            }
            copied = to;
        }
        out.push_str(&text[copied..]);
        hide_runs(&out)
    }

    /// The cuts [`secret_cuts`] finds in the whole text, seen from a region
    /// that starts at byte `at`.
    #[derive(Clone, Copy)]
    struct Whole<'a> {
        cuts: &'a [(usize, usize)],
        at: usize,
    }

    impl<'a> Whole<'a> {
        fn at(self, at: usize) -> Whole<'a> {
            Whole { at, ..self }
        }

        /// The cuts that cross `at..at + len`, clipped to it and relative to
        /// `at`. The cuts are in order and apart, so a binary search finds
        /// the first.
        fn within(self, len: usize) -> impl Iterator<Item = (usize, usize)> + 'a {
            let (from, to) = (self.at, self.at + len);
            let first = self.cuts.partition_point(|&(_, b)| b <= from);
            self.cuts[first..]
                .iter()
                .take_while(move |&&(a, _)| a < to)
                .map(move |&(a, b)| (a.max(from) - from, b.min(to) - from))
        }
    }

    /// Where the magnet link at `k` in `text[pos..]` ends. It ends only at a
    /// hard stop (see [`magnet_end`]), never at a soft end or an IPv6 `]`
    /// (`dn=Name,2020`, `tr=udp://[::1]:6969/`). A URL glued to it stays in
    /// it, and the magnet runs on to that URL's end, past its userinfo: each
    /// `://` it runs over gets its userinfo searched.
    fn magnet_span(text: &str, pos: usize, k: usize, scheme: &mut Next, ats: &Ats) -> usize {
        let rest = &text[pos..];
        let mut end = magnet_end(rest, k);
        let Some(mut n) = scheme
            .from(text, pos + k)
            .map(|n| n - pos)
            .filter(|&n| n < end)
        else {
            return end;
        };
        loop {
            let next = scheme.from(text, pos + n + 3).map(|m| m - pos);
            let bound = next.unwrap_or(rest.len()) - (n + 3);
            if let Some(at) = userinfo_in_text(text, pos + n + 3, bound, ats) {
                let after = n + 3 + at + 1;
                if after >= end {
                    end = magnet_end(rest, after);
                }
            }
            match next {
                Some(m) if m < end => n = m,
                _ => return end,
            }
        }
    }

    /// Magnet parameters (BEP 9 and the common extras), to tell a word that
    /// carries a magnet on past a raw space (`dn=a b&tr=…`).
    const MAGNET_KEYS: &[&str] = &[
        "xt", "dn", "tr", "xl", "ws", "as", "xs", "kt", "mt", "so", "x.pe",
    ];

    /// Where a magnet link, or the rest of one from `from`, ends in `rest`:
    /// at a hard stop, past `\`-escaped characters (a `Debug` string's `\"`).
    /// A word after it that carries a magnet parameter (`a&tr=…`) carries the
    /// magnet on. A display name or keywords (`dn`, `kt`) may hold any number
    /// of raw spaces and line breaks, so when the stop falls in one of those,
    /// any later such word carries it on, and with none the magnet runs to the
    /// text's end. Never too little.
    fn magnet_end(rest: &str, from: usize) -> usize {
        let mut k = from;
        // Where the parameter the scan is in starts.
        let mut param = from;
        loop {
            while let Some(c) = rest[k..].chars().next() {
                if c == '\\' {
                    k += 1;
                    k += rest[k..].chars().next().map_or(0, char::len_utf8);
                    continue;
                }
                if hard_stop(c) {
                    break;
                }
                if matches!(c, '?' | '&' | ';') {
                    param = k + 1;
                } else if c == '%' && ["%26", "%3f"].iter().any(|e| starts_ci(&rest[k..], e)) {
                    param = k + 3;
                }
                k += c.len_utf8();
            }
            if k >= rest.len() {
                return rest.len();
            }
            let value = &rest[param..k];
            let name_end = value
                .find('=')
                .into_iter()
                .chain(find_ci_bytes(value.as_bytes(), b"%3d"))
                .min()
                .unwrap_or(value.len());
            let free = ["dn", "kt"]
                .iter()
                .any(|n| value[..name_end].eq_ignore_ascii_case(n));
            // A name or keywords may hold any number of raw spaces and line
            // breaks: the rest of the text goes. (The runner withdrew a
            // narrowing here; see the decisions file.)
            if free {
                return rest.len();
            }
            // After any other stop, the next word carries the magnet on if it
            // carries a magnet parameter.
            let word = k + rest[k..]
                .find(|c: char| !hard_stop(c))
                .unwrap_or(rest.len() - k);
            let word_end = word + rest[word..].find(hard_stop).unwrap_or(rest.len() - word);
            if !carries_magnet_param(&rest[word..word_end]) {
                return k;
            }
            k = word;
            param = word;
        }
    }

    /// Whether `word` holds `&<key>=` (or `%26<key>%3D`) for a magnet key.
    fn carries_magnet_param(word: &str) -> bool {
        let b = word.as_bytes();
        (0..b.len()).any(|j| {
            let after = match b[j] {
                b'&' => j + 1,
                b'%' if starts_ci(&word[j..], "%26") => j + 3,
                _ => return false,
            };
            MAGNET_KEYS.iter().any(|key| {
                word.get(after..after + key.len())
                    .is_some_and(|k| k.eq_ignore_ascii_case(key))
                    && (word[after + key.len()..].starts_with('=')
                        || starts_ci(&word[after + key.len()..], "%3d"))
            })
        })
    }

    /// Whether `s` starts with `prefix`, ignoring ASCII case.
    fn starts_ci(s: &str, prefix: &str) -> bool {
        s.as_bytes()
            .get(..prefix.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(prefix.as_bytes()))
    }

    /// `text` with URL forms that lack a raw `://` written with one, so
    /// [`scrub_text_on`] finds them (X-log-url-redact-2):
    /// - a `:` and two `/`, any of them percent-encoded once or twice or the
    ///   `/` JSON-escaped (`http:%2F%2F`, `http%3A%2F%2F`, `http%3A//`,
    ///   `http:\/\/`, `http:%2F/`);
    /// - a known scheme and a single `/` (`http:/u:p@h`), `file` aside;
    /// - a network-path reference at a word's start (`//u:p@h`) with an `@`
    ///   after it on the same line.
    ///
    /// The URL then shows with a plain `://`, whatever it was written with.
    /// With `keep_values`, a separator inside a credential's value (what
    /// [`redact_secrets`] would hide) is left as it is, so the value stays
    /// one and is hidden whole.
    fn normalize_separators(text: &str, keep_values: bool) -> std::borrow::Cow<'_, str> {
        let b = text.as_bytes();
        if !b.contains(&b'/')
            && find_ci_bytes(b, b"%2f").is_none()
            && find_ci_bytes(b, b"%252f").is_none()
        {
            return text.into();
        }
        // A credential's value is never split (security review): one holding
        // an encoded `://` (`secret=https%3A%2F%2Fh/<secret>`, `token%3A%2F%2F
        // <secret>`) stays one value, which the credential rules hide whole.
        let cuts = match keep_values {
            true => secret_cuts(text),
            false => Vec::new(),
        };
        let mut cut = 0;
        let mut out = String::new();
        let mut copied = 0;
        let mut at = Next::new("@", false);
        let mut line = AnyOf::new(&[("\n", false), ("\r", false)]);
        let mut k = 0;
        // Whether `k` is in a word that holds a raw `://` already: a form inside
        // a URL is that URL's rules' (`https://h/{//u@<s>` keeps its path `@`).
        let mut in_url = false;
        while k < b.len() {
            while cuts.get(cut).is_some_and(|&(_, to)| to < k) {
                cut += 1;
            }
            if b[k].is_ascii_whitespace() {
                in_url = false;
            } else if b[k..].starts_with(b"://") {
                in_url = true;
            }
            // (what's replaced, what it becomes)
            let found = match b[k] {
                _ if in_url => None,
                b':' | b'%' => separator_len(text, k).map(|len| (len, "://")),
                b'/' if b.get(k + 1) == Some(&b'/') => {
                    let word_start = k == 0
                        || b[k - 1].is_ascii_whitespace()
                        || matches!(
                            b[k - 1],
                            b'"' | b'\'' | b'(' | b'<' | b'[' | b'{' | b'=' | b','
                        );
                    let host_next = b
                        .get(k + 2)
                        .is_some_and(|&c| c != b'/' && !c.is_ascii_whitespace());
                    // On the same line, or a `:` right after it (`//u:\n<s>@h`).
                    let colon = text[k + 2..]
                        .find(|c: char| matches!(c, ':' | '/') || c.is_whitespace())
                        .is_some_and(|j| text[k + 2 + j..].starts_with(':'));
                    // And not where a credential's value starts before that `@`
                    // (`//x Authorization: u@<secret>`): it would become a host.
                    let at_after = word_start
                        && host_next
                        && at.from(text, k + 2).is_some_and(|a| {
                            a - k <= USERINFO_LOOKAHEAD
                                && (colon || line.from(text, k).is_none_or(|l| l > a))
                                && cuts.get(cut).is_none_or(|&(from, _)| from > a)
                        });
                    at_after.then_some((2, "://"))
                }
                _ => None,
            };
            // Not where it touches a cut: inside one, or ending at one's start.
            let found =
                found.filter(|&(len, _)| cuts.get(cut).is_none_or(|&(from, _)| from > k + len));
            match found {
                Some((len, with)) => {
                    out.push_str(&text[copied..k]);
                    out.push_str(with);
                    k += len;
                    copied = k;
                    in_url = true;
                }
                None => k += 1,
            }
        }
        if copied == 0 {
            return text.into();
        }
        out.push_str(&text[copied..]);
        out.into()
    }

    /// How long the URL separator written another way at `k` in `text` is
    /// (see [`normalize_separators`]), if there is one there.
    fn separator_len(text: &str, k: usize) -> Option<usize> {
        // A scheme always comes before it (`[:/%2F` is no URL's).
        if !text[..k].ends_with(scheme_char) {
            return None;
        }
        let s = &text[k..];
        let colon = [":", "%3a", "%253a"]
            .iter()
            .find(|c| starts_ci(s, c))
            .map(|c| c.len())?;
        let slash = |from: usize| {
            ["/", "%2f", "%252f", "\\/"]
                .iter()
                .find(|c| starts_ci(&s[from..], c))
                .map(|c| c.len())
        };
        match slash(colon) {
            Some(one) => match slash(colon + one) {
                // A raw `://` is left as it is.
                Some(two) if !(colon == 1 && one == 1 && two == 1) => Some(colon + one + two),
                Some(_) => None,
                // A known scheme and a single raw `/` (`http:/u:p@h`), even
                // glued to what's before it (`%2Fftp:/`).
                None if colon == 1
                    && one == 1
                    && k > 0
                    && text.as_bytes()[k - 1].is_ascii_alphanumeric() =>
                {
                    KNOWN_SCHEMES
                        .iter()
                        .chain(OTHER_SCHEMES)
                        .filter(|&&known| known != "file")
                        .any(|known| {
                            k >= known.len()
                                && text.is_char_boundary(k - known.len())
                                && text[k - known.len()..k].eq_ignore_ascii_case(known)
                        })
                        .then_some(2)
                }
                None => None,
            },
            None => None,
        }
    }

    /// The text before a URL in `rest`, its scheme (`start..i`) included,
    /// scrubbed as plain text: a credential's value glued to `://`
    /// (`passkey=<k>://`) would otherwise be taken for a scheme. A scheme
    /// that's left whole goes through the passkey rules too.
    fn lead(rest: &str, start: usize, i: usize, carry: Option<String>, whole: Whole<'_>) -> String {
        let lead = plain(&rest[..i], carry, whole);
        let scheme = &rest[start..i];
        match lead.strip_suffix(scheme) {
            Some(before) if !scheme.is_empty() => format!("{before}{}", redact_runs(scheme)),
            _ => lead,
        }
    }

    /// Past an IPv6 literal host at `host` in `rest` (`[::1]`, hex digits,
    /// `:`, `.` and a zone's `%` up to the `]`), or `host` if there's none:
    /// its `]` doesn't end the URL.
    fn past_ipv6(rest: &str, host: usize) -> usize {
        if !rest[host..].starts_with('[') {
            return host;
        }
        let mut bound = rest.len().min(host + 64);
        while !rest.is_char_boundary(bound) {
            bound -= 1;
        }
        let literal = &rest[host + 1..bound];
        // In the strict reading, a zone after `%` may be any unreserved
        // characters (RFC 6874), not hex digits only.
        let zone_from = match strict() {
            true => literal.find('%').unwrap_or(literal.len()),
            false => literal.len(),
        };
        match literal
            .char_indices()
            .find(|&(k, c)| {
                !(c.is_ascii_hexdigit()
                    || matches!(c, ':' | '.' | '%')
                    || (k > zone_from
                        && (c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '~'))))
            })
            .map(|(k, _)| k)
            .filter(|&k| literal[k..].starts_with(']'))
        {
            // A malformed literal's extra `]` (`[::1]]:80/<passkey>`) doesn't
            // end the URL either.
            Some(close) => {
                let past = host + 1 + close + 1;
                past + rest[past..].bytes().take_while(|&b| b == b']').count()
            }
            None => host,
        }
    }

    /// Schemes a URL nested in another's path is split off at; any other
    /// run before a nested `://` may be the tail of a raw password, so it's
    /// hidden with what comes before it.
    const KNOWN_SCHEMES: &[&str] = &[
        "http", "https", "ws", "wss", "udp", "tcp", "ftp", "ftps", "sftp", "socks4", "socks4a",
        "socks5", "socks5h", "file",
    ];

    /// More schemes that take credentials, for a URL written with one `/`
    /// (`ssh:/u:p@h`); never split at, unlike [`KNOWN_SCHEMES`].
    const OTHER_SCHEMES: &[&str] = &[
        "ssh",
        "git",
        "svn",
        "smb",
        "s3",
        "ldap",
        "ldaps",
        "redis",
        "rediss",
        "mongodb",
        "postgres",
        "postgresql",
        "mysql",
        "amqp",
        "amqps",
        "mqtt",
        "mqtts",
        "rtsp",
        "irc",
        "ircs",
        "imap",
        "imaps",
        "pop3",
        "smtp",
        "smtps",
        "nntp",
        "telnet",
    ];

    fn known_scheme(scheme: &str) -> bool {
        KNOWN_SCHEMES.iter().any(|k| k.eq_ignore_ascii_case(scheme))
    }

    /// Where the scheme before the `://` at `nested` starts, backing no
    /// further than `scan`.
    fn scheme_start(rest: &str, scan: usize, nested: usize) -> usize {
        rest[..nested]
            .char_indices()
            .rev()
            .take_while(|&(j, c)| j >= scan && scheme_char(c))
            .last()
            .map_or(nested, |(j, _)| j)
    }

    /// A scheme's characters, and `_`: a passkey glued to a scheme
    /// (`/dl/<pass_key>http://`) is backed over whole, so the passkey rules
    /// see all of it.
    fn scheme_char(c: char) -> bool {
        c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.' | '_')
    }

    /// Where a URL starting at `scan` in `rest` ends, if it ends before
    /// `limit` (the next `://`); `None` if it runs on to `limit`.
    fn url_end_before(rest: &str, scan: usize, limit: usize) -> Option<usize> {
        if scan >= limit {
            return None;
        }
        rest[scan..limit]
            .char_indices()
            .find(|(_, c)| !url_char(*c))
            .map(|(j, _)| scan + j)
    }

    /// Where the userinfo's `@` is in what follows `scheme://` in free text,
    /// if there is one: `text[base..]` is what follows, and `next` is where
    /// the next `://` starts in it (or its length). Two rules, the wider wins
    /// ("never too little"):
    /// - up to a hard stop and the next `://`, the URL rules' [`userinfo`] (a
    ///   raw `,`, `'` or `)` stays inside the password, however long, and a
    ///   `/` before the `@` makes the URL ambiguous, so it's hidden whole);
    /// - within [`USERINFO_LOOKAHEAD`] bytes, the last `@`, so a raw space,
    ///   `"`, `<`, `>`, backtick or `/` in a password goes too.
    ///   - With a sign of userinfo (see [`marks_userinfo`]), the window runs
    ///     over line breaks and later `://`s, since a raw password may hold
    ///     either (`u:\n<secret>@h`, `u:@<secret>"://@h`). [`Ats`] finds that
    ///     `@` without a scan, so the text stays linear however many `://`
    ///     the window crosses.
    ///   - With none, it ends at a line break, the next `://`, and the later
    ///     of the first `/` and the first whitespace. So `see https://a.example
    ///     and me@x` loses `a.example and me` with it (over-redaction is
    ///     accepted), while `see https://a.example/p and me@x` keeps its path.
    fn userinfo_in_text(text: &str, base: usize, next: usize, ats: &Ats) -> Option<usize> {
        let after = &text[base..base + next];
        let hard = after.find(hard_stop).unwrap_or(after.len());
        let narrow = after[..hard].rfind('@');
        let authority_end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let authority = &after[..authority_end.min(hard)];
        // A `://` with no scheme before it is no URL's own: it may be inside
        // a raw password (`u:://<secret>@h`), as may a `://` the authority
        // runs straight into (`u://<secret>@h`, whose `:` is the password's).
        let no_scheme = base < 3 || !text[..base - 3].ends_with(scheme_char);
        let runs_into_next = authority.len() == after.len() && base + next < text.len();
        // Only `file` has an empty authority (`ftp:///\n<secret>@h`).
        let file = base >= 7
            && text[..base - 3].is_char_boundary(base - 7)
            && text[base - 7..base - 3].eq_ignore_ascii_case("file");
        let marked = narrow.is_some()
            || no_scheme
            || runs_into_next
            || (authority.is_empty() && !file)
            || marks_userinfo(authority, hard < authority_end);
        let wide = match marked {
            true => {
                let to = text.len().min(base + USERINFO_LOOKAHEAD);
                ats.last_in(text, base, to).map(|at| at - base)
            }
            false => {
                let mut bound = after.len().min(USERINFO_LOOKAHEAD);
                while !after.is_char_boundary(bound) {
                    bound -= 1;
                }
                let window = &after[..bound];
                // With no sign of userinfo the window ends at a line break:
                // it runs over `/` and the other hard stops, since a raw
                // password may hold them with nothing marking the userinfo
                // (`http://<s>/"@h/`). (The runner withdrew a narrowing here;
                // see the decisions file.)
                let window = &window[..window.find(['\n', '\r']).unwrap_or(window.len())];
                window.rfind('@')
            }
        };
        narrow.max(wide)
    }

    /// Whether an authority with no `@` (what follows `scheme://` up to the
    /// first `/`, `?`, `#` or hard stop) still shows userinfo: a `:` with no
    /// port number after it (`u:<secret>`), a character no host holds (`%`,
    /// `'`, `,`, `=`…: `u%3A<secret>`), or nothing at all before a hard stop
    /// (`ssh://\n<secret>@h`).
    fn marks_userinfo(authority: &str, hard_stop_first: bool) -> bool {
        if authority.is_empty() {
            return hard_stop_first;
        }
        let (host, port) = match authority.strip_prefix('[') {
            // An IPv6 literal, then an optional port.
            Some(inner) => match inner.find(']') {
                Some(close) => {
                    let literal = &inner[..close];
                    if !literal
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.' | b'%'))
                    {
                        return true;
                    }
                    ("", &inner[close + 1..])
                }
                None => return true,
            },
            None => match authority.rsplit_once(':') {
                Some((host, _)) => (host, &authority[host.len()..]),
                None => (authority, ""),
            },
        };
        let port_ok = port.is_empty()
            || port
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        !port_ok
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    }

    /// The `Debug` forms of `url::Url` (and `reqwest::Url`, the same type)
    /// carry their parts as fields with no `://` (`Url { scheme: "https",
    /// username: "u", password: Some("p"), …, path: "/ann/<passkey>", query:
    /// Some("passkey=k"), fragment: Some("f") }`): the password, username,
    /// query and fragment go, and a path keeps only what the URL rules keep.
    fn scrub_debug_forms(text: &str) -> std::borrow::Cow<'_, str> {
        // The field, whether its value is an `Option`, whether it's the path.
        const FIELDS: &[(&str, bool, bool)] = &[
            ("password: ", true, false),
            ("username: ", false, false),
            ("query: ", true, false),
            ("fragment: ", true, false),
            ("path: ", false, true),
        ];
        if !text.contains(": Some(") && !text.contains(": \"") {
            return text.into();
        }
        let b = text.as_bytes();
        let field_at = |k: usize| {
            (k == 0 || !name_char(b[k - 1]))
                && FIELDS
                    .iter()
                    .any(|(f, ..)| b[k..].starts_with(f.as_bytes()))
        };
        let mut hidden = Hidden::new(text);
        let mut out = String::with_capacity(text.len());
        let mut copied = 0;
        let mut i = 0;
        while i < b.len() {
            let field = field_at(i)
                .then(|| {
                    FIELDS
                        .iter()
                        .find(|(f, ..)| b[i..].starts_with(f.as_bytes()))
                })
                .flatten();
            let Some(&(f, option, path)) = field else {
                i += 1;
                continue;
            };
            // `"…"`, or `Some("…")`, pretty-printed (`{:#?}`) or not.
            let mut from = i + f.len();
            if option {
                if !b[from..].starts_with(b"Some(") {
                    i = from;
                    continue;
                }
                from = skip_space(b, from + 5);
            }
            if b.get(from) != Some(&b'"') {
                i = from;
                continue;
            }
            let from = from + 1;
            // To the closing quote, past escaped ones (`Debug` escapes them).
            let mut to = from;
            while to < b.len() && b[to] != b'"' {
                to += if b[to] == b'\\' { 2 } else { 1 };
            }
            let value_end = to.min(b.len());
            // A replacement never takes a `://` with it (`username: "http://u:
            // "p@h/`, a raw `"` in a URL's password): the field's rule stops at
            // that URL's scheme, `scheme://` stays, and the rest of the value
            // goes, so the URL rules still find the `@` after the quote.
            let mut to = value_end;
            let mut url = None;
            if let Some(c) = text[from..to].find("://") {
                to = text[from..from + c]
                    .char_indices()
                    .rev()
                    .take_while(|&(_, ch)| scheme_char(ch))
                    .last()
                    .map_or(from + c, |(j, _)| from + j);
                url = Some(from + c + 3);
            }
            if from < copied {
                // Inside a value already scrubbed (see below).
                i = from;
                continue;
            }
            hidden.copy(&mut out, copied, from);
            // A stray field that runs over another (`path: "a fragment:
            // Some("f")`) would keep that one's secret: the value is scrubbed
            // whole, and the field inside is read again from its name. Its
            // opening quote is this value's closing one, so its value starts
            // after `to`.
            let inner = (from..to).find(|&k| field_at(k));
            // A value that starts inside a credential's value the free-text
            // rules read (`username: "bob_key=", password: "<s>"`) goes whole,
            // a path's too.
            let covered = hidden.covers(from, to);
            let whole = match path {
                _ if to == from => false,
                true if covered => true,
                // A magnet is written as one, so the URL rules still run it on
                // over what follows (`path: "magnet:s3://…") @<s>`; review).
                true if raw_magnets().from(&text[from..to], 0).is_some() => {
                    out.push_str("magnet:");
                    out.push_str(REDACTED);
                    hidden.hid(from, to);
                    false
                }
                // An `@` hides the path, as the URL rules do (`finish`).
                true if text[from..to].contains('@') => true,
                true => {
                    let (scrubbed, cut) = scrub_path(&text[from..to]);
                    out.push_str(&scrubbed);
                    // What the path rules hid of it (its values, and with one
                    // holding a `/`, all after it) may hold a credential's name.
                    for (a, b) in secret_cuts(&text[from..to]) {
                        hidden.hid(from + a, from + b);
                    }
                    if let Some(c) = cut {
                        hidden.hid(from + c, to);
                        // As an `@` is kept: a `/` before a userinfo's `@` makes
                        // the URL rules hide the URL whole (`://path: "key:/"@`).
                        out.push('/');
                    }
                    false
                }
                false => true,
            };
            if whole {
                out.push_str(REDACTED);
                hidden.hid(from, to);
            }
            // A value holding an `@` keeps one after it: the field's name may be
            // inside a URL's raw password (`http://u:a path: "b@h/`), whose `@`
            // the URL rules then still find.
            if text[from..to].contains('@') {
                out.push('@');
            }
            if let Some(sep) = url {
                // `[redacted]@` marks it as userinfo, so the URL rules read a
                // password that runs on past the quote, `/` and all.
                let s = &text[to..sep - 3];
                out.push_str(if known_scheme(s) { s } else { REDACTED });
                out.push_str("://");
                out.push_str(REDACTED);
                out.push('@');
            }
            copied = value_end;
            i = inner.unwrap_or(value_end.max(from));
        }
        hidden.copy(&mut out, copied, text.len());
        out.into()
    }

    /// What [`scrub_debug_forms`] hides beyond the fields' values: the values
    /// of credential names inside what it hid (runner's review). A field's
    /// value replaced whole may hold a credential's name, or open its value
    /// (`username: "bob_key=", password: "<s>"`: `bob_key=`'s value runs to
    /// the next quote, over `password: `). The free-text rules would have
    /// read those names, so their values, read from the original text by
    /// [`secret_cuts`], go too: each cut that overlaps a hidden region or
    /// starts right after it, and then each cut that does so for one of
    /// those, and so on. A cut stops at a `://` or a raw magnet, which the
    /// URL rules hide as before, and never hides an `@` without leaving one.
    struct Hidden<'a> {
        text: &'a str,
        /// The free-text rules' cuts over the original text, in order.
        cuts: Vec<(usize, usize)>,
        /// The first cut not yet taken.
        next: usize,
        /// The cuts taken and not yet written, in order.
        pending: std::collections::VecDeque<(usize, usize)>,
    }

    impl<'a> Hidden<'a> {
        fn new(text: &'a str) -> Hidden<'a> {
            Hidden {
                text,
                cuts: secret_cuts(text),
                next: 0,
                pending: std::collections::VecDeque::new(),
            }
        }

        /// `from..to` was hidden: the cuts it holds or opens are taken.
        fn hid(&mut self, from: usize, to: usize) {
            // Cuts that end before it can't be reached any more.
            while self.cuts.get(self.next).is_some_and(|&(_, b)| b <= from) {
                self.next += 1;
            }
            while let Some(&(a, b)) = self.cuts.get(self.next) {
                // Right after it: a quote and a space at most.
                if a > to + 2 {
                    break;
                }
                self.next += 1;
                let a = a.max(to);
                if b <= a {
                    // All inside what's hidden already.
                    continue;
                }
                // Never past a `://` or a raw magnet.
                let stop = self.text[a..b]
                    .find("://")
                    .into_iter()
                    .chain(raw_magnets().from(&self.text[a..b], 0))
                    .min()
                    .map_or(b, |s| a + s);
                if stop > a {
                    self.pending.push_back((a, stop));
                }
            }
        }

        /// Whether a taken cut overlaps `from..to`.
        fn covers(&self, from: usize, to: usize) -> bool {
            self.pending
                .iter()
                .any(|&(a, b)| a < to.max(from + 1) && b > from)
        }

        /// `text[from..to]` written to `out`, the taken cuts in it hidden.
        fn copy(&mut self, out: &mut String, from: usize, to: usize) {
            let mut at = from;
            while at < to {
                while self.pending.front().is_some_and(|&(_, b)| b <= at) {
                    self.pending.pop_front();
                }
                let Some(&(a, b)) = self.pending.front() else {
                    break;
                };
                if a >= to {
                    break;
                }
                let (s, e) = (a.max(at), b.min(to));
                out.push_str(&self.text[at..s]);
                out.push_str(REDACTED);
                if self.text[s..e].contains('@') {
                    out.push('@');
                }
                // A cut clipped at `to` keeps its rest for the next copy.
                if b <= to {
                    self.pending.pop_front();
                }
                self.hid(s, e);
                at = e;
            }
            out.push_str(&self.text[at..to]);
        }
    }

    /// A bearer token's characters, and `%` and `:`, so a credential glued
    /// on behind one goes with it (`Bearer passkey%3D<k>`).
    fn token_char(b: u8) -> bool {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'_' | b'-' | b'.' | b'~' | b'+' | b'/' | b'=' | b'%' | b':'
            )
    }

    fn name_char(b: u8) -> bool {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
    }

    /// Secrets in free text with no URL around them: Lodestar's own keys and
    /// tokens (`lsk_…`, `lsf_…`), `Bearer …`, and the value after a
    /// credential-like name and `=` or `:` (`X-Api-Key: …`, `/feed?apikey=…`,
    /// `token = …`), quoted or not (`password: "…"`, `{"x-api-key": "…"}`,
    /// `token='…'`).
    pub(super) fn redact_secrets(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut copied = 0;
        for (from, to) in secret_cuts(text) {
            out.push_str(&text[copied..from]);
            out.push_str(REDACTED);
            copied = to;
        }
        out.push_str(&text[copied..]);
        out
    }

    /// The byte ranges [`redact_secrets`] replaces, in order and apart: the
    /// text's own, and in the strict reading ([`strictly`]) those of the same
    /// text with each percent escape before a name's character blanked
    /// ([`escapes_blanked`]) too, so a name glued to an escape is a word of
    /// its own as well. Their union: the second reading only adds cuts.
    fn secret_cuts(text: &str) -> Vec<(usize, usize)> {
        let mut cuts = secret_cuts_of(text, &[]);
        let mut more = false;
        if let Some(blanked) = escapes_blanked(text).filter(|_| strict()) {
            // The blanked copy may have blanked a non-ASCII character (in a
            // control sequence), so its cuts are widened to the characters
            // they touch in `text`.
            cuts.extend(secret_cuts_of(&blanked, &[]).into_iter().map(|(a, b)| {
                let mut end = b.min(text.len());
                while !text.is_char_boundary(end) {
                    end += 1;
                }
                (char_floor(text, a), end)
            }));
            more = true;
        }
        // At the third level, the cuts in the text as a viewer reads it
        // ([`normalised`]), each widened to the characters it came from.
        if let Some((seen, map, joins)) = strictest().then(|| normalised(text)).flatten() {
            cuts.extend(secret_cuts_of(&seen, &joins).into_iter().map(|(a, b)| {
                let mut end = map[b.min(seen.len())];
                while !text.is_char_boundary(end) {
                    end += 1;
                }
                (char_floor(text, map[a]), end)
            }));
            more = true;
        }
        if more {
            cuts.sort_unstable();
            let mut merged: Vec<(usize, usize)> = Vec::with_capacity(cuts.len());
            for (a, b) in cuts {
                match merged.last_mut() {
                    Some(last) if a <= last.1 => last.1 = last.1.max(b),
                    _ => merged.push((a, b)),
                }
            }
            cuts = merged;
        }
        cuts
    }

    thread_local! {
        /// The level of the strict reading under way ([`strictly`]); 0 for
        /// the usual reading.
        static STRICT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    }

    /// Whether the strict reading is under way, at any level.
    fn strict() -> bool {
        STRICT.with(|s| s.get()) >= 1
    }

    /// Whether the strict reading's second level is under way.
    fn stricter() -> bool {
        STRICT.with(|s| s.get()) >= 2
    }

    /// Whether the strict reading's third level is under way.
    fn strictest() -> bool {
        STRICT.with(|s| s.get()) >= 3
    }

    /// Whether the strict reading's fourth level is under way.
    fn fourth() -> bool {
        STRICT.with(|s| s.get()) >= 4
    }

    /// Whether the strict reading's fifth level is under way.
    fn fifth() -> bool {
        STRICT.with(|s| s.get()) >= 5
    }

    /// Whether the strict reading's `level` ([`strictly`]) can hide anything
    /// the usual one doesn't in `text`. Each rule of the first needs an
    /// escape (`%` or `\`), a `Bearer`, or a URL after another `://` (a span
    /// that a name may end); each rule the second adds needs a control
    /// sequence, a `Bearer`, a space before a quote and a separator, an
    /// escape that stands for an ESC, or an escape it reads further than the
    /// first does (a character reference, raw or itself escaped). The third's
    /// gate is [`needs_strictest`], the fourth's [`needs_fourth`].
    pub(super) fn needs_strict(text: &str, level: u8) -> bool {
        let b = text.as_bytes();
        match level {
            3 => needs_strict(text, 2) || needs_strictest(text),
            4 => needs_fourth(text),
            5 => needs_fifth(text),
            1 => {
                b.contains(&b'%')
                    || b.contains(&b'\\')
                    || find_ci_bytes(b, b"bearer").is_some()
                    || text.match_indices("://").nth(1).is_some()
            }
            _ => {
                b.contains(&0x1b)
                    || find_ci_bytes(b, b"bearer").is_some()
                    // Space before a quote and a separator (`"token ": …`).
                    || b.windows(2).enumerate().any(|(k, w)| {
                        w[0].is_ascii_whitespace()
                            && matches!(w[1], b'"' | b'\'')
                            && matches!(b.get(skip_space(b, k + 2)), Some(b':' | b'='))
                    })
                    || {
                    // An escape that reads further at level 2: a character
                    // reference, raw or itself escaped.
                    let mut k = 0;
                    loop {
                        let Some(at) = b[k..].iter().position(|c| matches!(c, b'%' | b'\\' | b'&'))
                        else {
                            break false;
                        };
                        k += at;
                        let (wide, byte) = strictly(2, || escape_at(b, k));
                        if wide > strictly(1, || escape_at(b, k).0) || (wide > 0 && byte == 0x1b) {
                            break true;
                        }
                        k += wide.max(1);
                    }
                }
            }
        }
    }

    /// Whether the third level can hide more than the second in `text`: an
    /// escape it reads ([`reads_an_escape`]), a control byte, a backtick, a
    /// `bearer` anywhere, or a non-ASCII quote or space.
    fn needs_strictest(text: &str) -> bool {
        let b = text.as_bytes();
        find_ci_bytes(b, b"bearer").is_some()
            || b.iter().enumerate().any(|(k, &c)| match c {
                b'`' | 0x0b | 0x1b => true,
                b'\\' => {
                    reads_an_escape(b, k)
                        || matches!(b.get(k + 1), Some(b'n' | b'r' | b'b' | b'f' | b'v'))
                }
                b'%' | b'&' => reads_an_escape(b, k),
                _ => false,
            })
            || (!text.is_ascii() && text.chars().any(|c| look_alike_stand(c).is_some()))
    }

    /// Whether the fourth level can hide more than the third in `text`: one
    /// of [`fourth_forms`] in it, with look-alike separators read as ASCII,
    /// or in the viewer's reading of it; a character a viewer doesn't show
    /// or an escape for one; a corner-bracket quote; or a `]` on a line the
    /// third level reads (an OSC may end there).
    fn needs_fourth(text: &str) -> bool {
        let b = text.as_bytes();
        fourth_forms(b)
            // With look-alike separators read as the ASCII ones.
            || (!text.is_ascii() && fourth_forms(super::ascii_separators(text, true).as_bytes()))
            || (!text.is_ascii()
                && ((0..b.len()).any(|k| invisible_len(b, k).is_some())
                    || text.chars().any(|c| matches!(c, '\u{300c}'..='\u{300f}' | '\u{ff62}' | '\u{ff63}'))))
            || (needs_strictest(text)
                && (b.contains(&b']')
                    // A look-alike separator on a line the third level reads.
                    || (!text.is_ascii()
                        && text
                            .chars()
                            .any(|c| matches!(super::look_alike(c, true), Some(':' | '='))))
                    || (0..b.len()).any(|k| {
                        matches!(b[k], b'&' | b'\\' | b'%') && invisible_escape_len(b, k).is_some()
                    })
                    || strictly(4, || normalised(text))
                        .is_some_and(|(seen, _, _)| fourth_forms(seen.as_bytes()))))
    }

    /// The forms only the fourth level reads: a closing bracket before a
    /// separator, `=>` and `->`, a separator then another (a quote between
    /// either pair or not), empty quotes with a name's character after them,
    /// and `+` padding.
    fn fourth_forms(b: &[u8]) -> bool {
        b.iter().enumerate().any(|(k, &c)| match c {
            // A closer before a separator, or before a quote and one.
            b']' | b'>' | b')' | b'}' => {
                let at = skip_space(b, k + 1);
                let at = match b.get(at) {
                    Some(b'"' | b'\'') => skip_space(b, at + 1),
                    _ => at,
                };
                matches!(b.get(at), Some(b':' | b'='))
            }
            b'"' | b'\'' => b.get(k + 1) == Some(&c) && b.get(k + 2).is_some_and(|&n| name_char(n)),
            b':' | b'=' => {
                let at = skip_space(b, k + 1);
                let at = match b.get(at) {
                    Some(b'"' | b'\'') => skip_space(b, at + 1),
                    _ => at,
                };
                (c == b'=' && b.get(k + 1) == Some(&b'>')) || matches!(b.get(at), Some(b':' | b'='))
            }
            // `+` before a separator, or before a quote or bracket and one.
            b'+' => {
                let at = skip_space(b, k + 1);
                let at = match b.get(at) {
                    Some(b'"' | b'\'' | b']' | b'>' | b')' | b'}') => skip_space(b, at + 1),
                    _ => at,
                };
                matches!(b.get(at), Some(b':' | b'='))
            }
            b'-' => b.get(k + 1) == Some(&b'>'),
            _ => false,
        })
    }

    /// The fifth level's gate: the fourth's, or a form only the fifth reads
    /// ([`fifth_forms`]) in the line, with look-alike separators read as the
    /// ASCII ones, or in its viewer's reading; or, on a line that isn't
    /// ASCII, an arrow, a look-alike dash or the 8-bit CSI.
    fn needs_fifth(text: &str) -> bool {
        let b = text.as_bytes();
        needs_fourth(text)
            || fifth_forms(b)
            // An escape for an arrow or a dash that isn't ASCII.
            || (0..b.len()).any(|k| matches!(b[k], b'&' | b'%' | b'\\') && escaped_arrow(b, k))
            || (!text.is_ascii()
                && (fifth_forms(super::ascii_separators(text, true).as_bytes())
                    || text
                        .chars()
                        .any(|c| arrow_like(c) || (dash_like(c) && c != '-') || c == '\u{9b}')))
            || (needs_strictest(text)
                && strictly(5, || normalised(text))
                    .is_some_and(|(seen, _, _)| fifth_forms(seen.as_bytes())))
    }

    /// The forms only the fifth level reads: two or more of a name's
    /// decorations before a separator, an arrow (dashes, any space, `>`), an
    /// OSC's body straight after a separator, and the end of an ESC's escape
    /// straight before one.
    fn fifth_forms(b: &[u8]) -> bool {
        (0..b.len()).any(|k| {
            let c = b[k];
            let decorated = matches!(c, b'"' | b'\'' | b']' | b'>' | b')' | b'}' | b'+' | b'/')
                && decorations_before_a_separator(b, k);
            // After a separator, an OSC's body, or what level 5 passes over
            // before a value that the levels below don't: `+`, an ESC or an
            // 8-bit CSI.
            let after_separator = matches!(c, b':' | b'=' | b'>') && {
                let at = skip_space(b, k + 1);
                match b.get(at) {
                    Some(b']') => b.get(at + 1).is_some_and(u8::is_ascii_digit),
                    Some(b'+' | 0x1b | 0xc2) => true,
                    _ => false,
                }
            };
            let arrow = c == b'-'
                && b[k + 1..]
                    .iter()
                    .take(16)
                    .find(|&&n| !matches!(n, b'-' | b' ' | b'\t' | 0x80..))
                    .is_some_and(|&n| n == b'>');
            decorated || after_separator || arrow
        }) || esc_before_separator(b)
    }

    /// Whether two or more of a name's decorations (quotes, closing brackets,
    /// `/>`, indexes, `+`), with any space among them, start at `k` in `b`,
    /// within 64 bytes, and a separator follows them.
    fn decorations_before_a_separator(b: &[u8], k: usize) -> bool {
        let bound = (k + 64).min(b.len());
        let (mut j, mut items) = (k, 0);
        while j < bound {
            j += match b[j] {
                b'"' | b'\'' | b']' | b'>' | b')' | b'}' | b'+' => 1,
                b' ' | b'\t' => {
                    j += 1;
                    continue;
                }
                b'/' if b.get(j + 1) == Some(&b'>') => 2,
                b'[' => match (j + 1..bound).find(|&c| b[c] == b']') {
                    Some(close) => close + 1 - j,
                    None => return false,
                },
                _ => break,
            };
            items += 1;
        }
        items >= 2
            && (matches!(b.get(j), Some(b':' | b'=' | b'-'))
                || b[j.min(b.len())..].starts_with(b"%3"))
    }

    /// Whether a separator's start in `b` (or an escape that may stand for
    /// one) follows what an ESC, raw or escaped, ends with (a reference's
    /// `27;` or `1b;`, a hex `1b` or `1b}`, an octal `033`, or `\e`), with
    /// only an introducer, parameter and intermediate bytes between them. One
    /// pass, looking a few bytes back at each, so it stays linear however
    /// long the escape or the run.
    fn esc_before_separator(b: &[u8]) -> bool {
        // Whether the bytes since the last ESC's end could all belong to a
        // control sequence: an introducer, parameter and intermediate bytes.
        let mut run = false;
        for k in 0..b.len() {
            if (run || after_esc(b, k)) && matches!(b[k], b':' | b'=' | b'-' | b'%' | b'&' | b'\\')
            {
                return true;
            }
            run = b[k] == 0x1b
                || ((run || after_esc(b, k))
                    && ((0x20..=0x3f).contains(&b[k]) || matches!(b[k], b'[' | b'(' | b')')));
        }
        false
    }

    /// Whether what stands before `k` in `b` is how an ESC, raw or escaped,
    /// ends ([`esc_before_separator`]).
    fn after_esc(b: &[u8], k: usize) -> bool {
        const ENDS: [&[u8]; 7] = [b"27;", b"1b;", b"1b", b"1b}", b"033", b"\\e", b"27"];
        (k >= 1 && b[k - 1] == 0x1b)
            || ENDS
                .iter()
                .any(|e| k >= e.len() && b[k - e.len()..k].eq_ignore_ascii_case(e))
    }

    /// `text` with each OSC (an operating-system command: ESC `]` to its
    /// terminator, raw or escaped) replaced by spaces, and the OSCs' text
    /// apart; `None` if it has none.
    pub(super) fn osc_blanked(text: &str) -> Option<(String, String)> {
        let b = text.as_bytes();
        let mut out = b.to_vec();
        let mut taken = String::new();
        let mut k = 0;
        while k < b.len() {
            match control_len(b, k) {
                0 => k += escape_at(b, k).0.max(1),
                n => {
                    // An OSC: its `]` right after the ESC, raw or escaped
                    // however long the escape.
                    let intro = match escape_at(b, k) {
                        (m, 0x1b) if m > 0 => m,
                        _ => 1,
                    };
                    if b.get(k + intro) == Some(&b']') {
                        out[k..k + n].fill(b' ');
                        taken.push_str(&text[k..k + n]);
                        taken.push(' ');
                    }
                    k += n;
                }
            }
        }
        // Whole sequences were replaced, by ASCII.
        (!taken.is_empty()).then(|| {
            (
                String::from_utf8(out).expect("whole sequences replaced"),
                taken,
            )
        })
    }

    /// Whether a viewer shows nothing for `c`: zero-width and joining
    /// characters, direction marks and controls, invisible operators,
    /// fillers, variation selectors, tags, the byte-order mark and the soft
    /// hyphen.
    pub(super) fn invisible(c: char) -> bool {
        matches!(
            c,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{115f}'
                | '\u{17b4}'
                | '\u{180b}'..='\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e007f}'
        )
    }

    /// The length of the character at `k` in `b` if it's one a viewer
    /// doesn't show ([`invisible`]).
    pub(super) fn invisible_len(b: &[u8], k: usize) -> Option<usize> {
        let n = match *b.get(k)? {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return None,
        };
        let c = std::str::from_utf8(b.get(k..k + n)?).ok()?.chars().next()?;
        invisible(c).then_some(n)
    }

    /// The length of the escape at `k` in `b` if it stands for a character a
    /// viewer doesn't show: a reference (`&#…;`, `&#x…;`, or a name such as
    /// `&shy;`), a backslash escape (`\\u…`, `\\u{…}`, `\\U…`), or the percent
    /// escapes of its UTF-8 bytes.
    pub(super) fn invisible_escape_len(b: &[u8], k: usize) -> Option<usize> {
        const NAMES: [(&[u8], u32); 5] = [
            (b"shy;", 0xad),
            (b"zwnj;", 0x200c),
            (b"zwj;", 0x200d),
            (b"lrm;", 0x200e),
            (b"rlm;", 0x200f),
        ];
        escaped_char(b, k, &NAMES)
            .filter(|&(_, c)| invisible(c))
            .map(|(len, _)| len)
    }

    /// The length of the escape at `k` in `b` and the character it stands
    /// for: a reference (`&#…;`, `&#x…;`, or one of `names`), a backslash
    /// escape (`\\u…`, `\\u{…}`, `\\U…`), or the percent escapes of its UTF-8
    /// bytes.
    fn escaped_char(b: &[u8], k: usize, names: &[(&[u8], u32)]) -> Option<(usize, char)> {
        let hex = |from: usize, max: usize| {
            let n = b
                .get(from..)?
                .iter()
                .take(max)
                .take_while(|c| c.is_ascii_hexdigit())
                .count();
            let v = u32::from_str_radix(std::str::from_utf8(&b[from..from + n]).ok()?, 16).ok()?;
            Some((n, v))
        };
        let (len, cp) = match *b.get(k)? {
            b'&' => match b.get(k + 1)? {
                b'#' => {
                    let (n, v) = match b.get(k + 2)? {
                        b'x' | b'X' => hex(k + 3, 8).map(|(n, v)| (n + 1, v))?,
                        _ => {
                            let n = b[k + 2..]
                                .iter()
                                .take(8)
                                .take_while(|c| c.is_ascii_digit())
                                .count();
                            (
                                n,
                                std::str::from_utf8(&b[k + 2..k + 2 + n])
                                    .ok()?
                                    .parse()
                                    .ok()?,
                            )
                        }
                    };
                    let end = k + 2 + n;
                    (end + usize::from(b.get(end) == Some(&b';')) - k, v)
                }
                _ => {
                    let (name, v) = names.iter().find(|(n, _)| b[k + 1..].starts_with(n))?;
                    (1 + name.len(), *v)
                }
            },
            b'\\' => match b.get(k + 1)? {
                b'u' if b.get(k + 2) == Some(&b'{') => {
                    let (n, v) = hex(k + 3, 6)?;
                    (b.get(k + 3 + n) == Some(&b'}')).then_some((n + 4, v))?
                }
                b'u' => hex(k + 2, 4)
                    .filter(|&(n, _)| n == 4)
                    .map(|(_, v)| (6, v))?,
                b'U' => hex(k + 2, 8)
                    .filter(|&(n, _)| n == 8)
                    .map(|(_, v)| (10, v))?,
                _ => return None,
            },
            b'%' => {
                // The percent escapes of one character's UTF-8 bytes.
                let byte = |at: usize| {
                    (b.get(at) == Some(&b'%'))
                        .then(|| {
                            hex(at + 1, 2)
                                .filter(|&(n, _)| n == 2)
                                .map(|(_, v)| v as u8)
                        })
                        .flatten()
                };
                let first = byte(k)?;
                let n = match first {
                    0xc2..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf4 => 4,
                    _ => return None,
                };
                let bytes = (0..n)
                    .map(|i| byte(k + 3 * i))
                    .collect::<Option<Vec<u8>>>()?;
                let c = std::str::from_utf8(&bytes).ok()?.chars().next()?;
                (3 * n, u32::from(c))
            }
            _ => return None,
        };
        char::from_u32(cp).map(|c| (len, c))
    }

    /// The names of references a viewer shows as an arrow or part of one.
    const ARROW_NAMES: [(&[u8], u32); 9] = [
        (b"gt;", 0x3e),
        (b"rarr;", 0x2192),
        (b"rArr;", 0x21d2),
        (b"srarr;", 0x2192),
        (b"minus;", 0x2212),
        (b"hyphen;", 0x2010),
        (b"dash;", 0x2010),
        (b"ndash;", 0x2013),
        (b"mdash;", 0x2014),
    ];

    /// Whether an escape at `k` in `b`, read within 32 bytes, stands for an
    /// arrow, an arrow's head or a dash that isn't ASCII.
    fn escaped_arrow(b: &[u8], k: usize) -> bool {
        escaped_char(&b[..(k + 32).min(b.len())], k, &ARROW_NAMES)
            .is_some_and(|(_, c)| arrow_like(c) || (dash_like(c) && c != '-'))
    }

    /// Whether `text` without its control sequences and the characters a
    /// viewer doesn't show holds `bearer`, `lsk_`, `lsf_` or `->` that it
    /// doesn't hold with them.
    pub(super) fn joins_a_keyword(text: &str) -> bool {
        let b = text.as_bytes();
        let joined_at = |level: u8| {
            strictly(level, || {
                let mut joined = Vec::with_capacity(b.len());
                let mut k = 0;
                while k < b.len() {
                    // At level 4, a character a viewer doesn't show, taken out
                    // as well.
                    if let Some(n) = invisible_len(b, k).filter(|_| fourth()) {
                        k += n;
                        continue;
                    }
                    match control_len(b, k) {
                        // Not one: past the whole escape there, if any, so a
                        // chain of escapes is read once.
                        0 => {
                            let n = escape_at(b, k).0.max(1);
                            joined.extend_from_slice(&b[k..k + n]);
                            k += n;
                        }
                        n => k += n,
                    }
                }
                joined
            })
        };
        let has = |s: &[u8]| {
            [b"bearer".as_slice(), b"lsk_", b"lsf_", b"->"]
                .iter()
                .filter(|w| find_ci_bytes(s, w).is_some())
                .count()
        };
        // The fourth level reads more only with a character a viewer doesn't
        // show or an OSC's end.
        has(&joined_at(3)) > has(b)
            || ((!text.is_ascii() || b.contains(&b']')) && has(&joined_at(4)) > has(b))
    }

    /// Whether an escape that the third level reads starts at `k` in `b`:
    /// a reference or a percent escape, or a backslash before punctuation or what
    /// an escape starts with (so a path's separators aren't).
    pub(super) fn reads_an_escape(b: &[u8], k: usize) -> bool {
        match b[k] {
            b'\\' => b.get(k + 1).is_some_and(|&c| {
                c.is_ascii_punctuation()
                    || matches!(c, b'u' | b'U' | b'x' | b'e' | b'E' | b't' | b'0'..=b'7')
            }),
            b'%' | b'&' => strictly(3, || escape_at(b, k).0) > 0,
            _ => false,
        }
    }

    /// What the third level reads a non-ASCII character as: `"` for a quote
    /// (at level 4, a corner bracket too), a space for spacing or a
    /// zero-width character; `None` for the rest. At level 4 the viewer's
    /// reading takes characters a viewer doesn't show ([`invisible_len`]) out
    /// before this.
    fn look_alike_stand(c: char) -> Option<u8> {
        match c {
            '\u{ab}'
            | '\u{bb}'
            | '\u{2018}'..='\u{201f}'
            | '\u{2032}'
            | '\u{2033}'
            | '\u{2039}'
            | '\u{203a}'
            | '\u{ff02}'
            | '\u{ff07}'
            | '\u{ff40}' => Some(b'"'),
            '\u{300c}'..='\u{300f}' | '\u{ff62}' | '\u{ff63}' if fourth() => Some(b'"'),
            '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}' => Some(b' '),
            c if c.is_whitespace() || c.is_control() => Some(b' '),
            _ => None,
        }
    }

    /// At the third level, `text` read the way a viewer shows it: each escape
    /// as the byte it stands for (a space for whitespace, a control byte or a
    /// byte above ASCII), control sequences gone, a backtick or look-alike
    /// quote as `"`, and other spacing as a space; twice, so an escape written
    /// with escapes reads too. With it, where each of its bytes came from in
    /// `text`, and `text.len()` after the last; and which of its places a
    /// control sequence was taken out of. `None` if it reads the same.
    pub(super) fn normalised(text: &str) -> Option<(String, Vec<usize>, Vec<bool>)> {
        let once = |text: &str| -> (String, Vec<usize>, Vec<bool>) {
            let b = text.as_bytes();
            let mut out = Vec::with_capacity(b.len());
            let mut map = Vec::with_capacity(b.len() + 1);
            let mut joins = Vec::new();
            let mut k = 0;
            while k < b.len() {
                let control = control_len(b, k);
                if control > 0 {
                    joins.push(out.len());
                    k += control;
                    continue;
                }
                // At level 4, an escape for a character a viewer doesn't show
                // is taken out as well.
                if let Some(n) = invisible_escape_len(b, k).filter(|_| fourth()) {
                    joins.push(out.len());
                    k += n;
                    continue;
                }
                // The escapes the third level reads, and a backslash's
                // whitespace escapes, which can only part words.
                let whitespace =
                    b[k] == b'\\' && matches!(b.get(k + 1), Some(b'n' | b'r' | b'b' | b'f' | b'v'));
                let (len, byte) = match whitespace || reads_an_escape(b, k) {
                    true => escape_at(b, k),
                    false => (0, 0),
                };
                // One that ends in a hex reference without its `;`, a name's
                // character next, stays as it is: its digits may have taken
                // the name's first letters, which the credential rules read
                // from inside it.
                let open_hex = len > 0 && b.get(k + len).is_some_and(|&c| name_char(c)) && {
                    let s = &b[k..k + len];
                    s.windows(2)
                        .rposition(|w| w[0] == b'#' && matches!(w[1], b'x' | b'X'))
                        .is_some_and(|p| s[p + 2..].iter().all(u8::is_ascii_hexdigit))
                };
                if open_hex {
                    out.extend_from_slice(&b[k..k + len]);
                    map.extend(k..k + len);
                    k += len;
                    continue;
                }
                if len > 0 {
                    // Whitespace a percent escape stands for reads as `+`,
                    // as a query writes it: inside a token it stays one.
                    out.push(match byte {
                        0x21..0x7f => byte,
                        _ if b[k] == b'%' && byte.is_ascii_whitespace() => b'+',
                        _ => b' ',
                    });
                    map.push(k);
                    k += len;
                    continue;
                }
                let c = text[k..].chars().next().expect("k is a char boundary");
                let n = c.len_utf8();
                // At level 4, characters a viewer doesn't show are taken out,
                // as control sequences are, so a name they part reads whole.
                if let Some(n) = invisible_len(b, k).filter(|_| fourth()) {
                    joins.push(out.len());
                    k += n;
                    continue;
                }
                let stand = match c {
                    // At level 4, a look-alike separator as the ASCII one.
                    c if fourth() && matches!(super::look_alike(c, true), Some(':' | '=')) => {
                        super::look_alike(c, true).map(|a| a as u8)
                    }
                    '`' => Some(b'"'),
                    c if c.is_ascii_whitespace() => None,
                    c => look_alike_stand(c),
                };
                match stand {
                    Some(s) => {
                        out.push(s);
                        map.push(k);
                    }
                    None => {
                        out.extend_from_slice(&b[k..k + n]);
                        map.extend(k..k + n);
                    }
                }
                k += n;
            }
            map.push(b.len());
            let mut joined = vec![false; out.len() + 1];
            for at in joins {
                joined[at] = true;
            }
            // Whole characters were copied, or ASCII written.
            (
                String::from_utf8(out).expect("whole characters or ASCII"),
                map,
                joined,
            )
        };
        let (first, first_map, first_joins) = once(text);
        let (second, second_map, second_joins) = once(&first);
        let map: Vec<usize> = second_map.iter().map(|&m| first_map[m]).collect();
        let joins = second_map
            .iter()
            .zip(&second_joins)
            .map(|(&m, &j)| j || first_joins[m])
            .collect();
        (second != text).then_some((second, map, joins))
    }

    /// `f` run as the strict reading at `level`: the credential and URL
    /// rules that check [`strict`] (and at level 2 [`stricter`]) read more
    /// widely. Its output is merged into the usual reading's, so it only
    /// hides more.
    pub(super) fn strictly<R>(level: u8, f: impl FnOnce() -> R) -> R {
        struct Reset(u8);
        impl Drop for Reset {
            fn drop(&mut self) {
                STRICT.with(|s| s.set(self.0));
            }
        }
        let _reset = Reset(STRICT.with(|s| s.replace(level)));
        f()
    }

    /// `text` with each escape ([`escape_at`]) that a name's character
    /// follows turned into spaces of the same length, or `None` if it has
    /// none. Byte offsets stay the same.
    fn escapes_blanked(text: &str) -> Option<String> {
        let b = text.as_bytes();
        let mut out = b.to_vec();
        let mut any = false;
        let mut k = 0;
        // Where the run of a name's characters before `k` starts, and where
        // it ends if control sequences come between it and `k`.
        let mut run = 0;
        let mut run_end = None;
        while k < b.len() {
            // At level 2, a control sequence is never content: it goes
            // wherever it is, and a name before it is still next to what
            // follows it.
            let csi = if stricter() { control_len(b, k) } else { 0 };
            if csi > 0 {
                out[k..k + csi].fill(b' ');
                any = true;
                run_end.get_or_insert(k);
                k += csi;
                continue;
            }
            let (len, byte) = escape_at(b, k);
            // At level 2, an escape that ends in a hex reference without its
            // `;` stays: the reference's digits may have taken the first
            // letters of a name, which `secret_cuts_of` reads from inside it.
            let open_hex = stricter() && len > 0 && {
                let s = &b[k..k + len];
                s.windows(2)
                    .rposition(|w| w[0] == b'#' && matches!(w[1], b'x' | b'X'))
                    .is_some_and(|p| s[p + 2..].iter().all(u8::is_ascii_hexdigit))
            };
            if len == 0 {
                if !name_char(b[k]) {
                    run = k + 1;
                    run_end = None;
                } else if run_end.is_some() {
                    run = k;
                    run_end = None;
                }
                k += 1;
                continue;
            }
            // An encoded `=` or `:` right after a credential's name is its
            // separator, and stays.
            let name_end = run_end.take().unwrap_or(k);
            let separator =
                matches!(byte, b'=' | b':') && run < name_end && credential(&text[run..name_end]);
            // Before a name's character. An encoded `%` is text (an IPv6
            // zone's `%25`).
            let blank = byte != b'%' && b.get(k + len).is_some_and(|&c| name_char(c));
            if !separator && blank && !open_hex {
                out[k..k + len].fill(b' ');
                any = true;
            }
            k += len;
            run = k;
        }
        // Whole characters were replaced, by ASCII: escapes are ASCII, and a
        // control sequence ends on an ASCII byte.
        any.then(|| String::from_utf8(out).expect("whole characters replaced by ASCII"))
    }

    /// The named references the third level also reads: the punctuation
    /// that separates and quotes.
    const SYNTAX_REFERENCES: &[(&[u8], u8)] = &[
        (b"equals;", b'='),
        (b"colon;", b':'),
        (b"semi;", b';'),
        (b"comma;", b','),
        (b"sol;", b'/'),
        (b"num;", b'#'),
        (b"lsqb;", b'['),
        (b"rsqb;", b']'),
        (b"lbrack;", b'['),
        (b"rbrack;", b']'),
        (b"lpar;", b'('),
        (b"rpar;", b')'),
        (b"lcub;", b'{'),
        (b"rcub;", b'}'),
        (b"lbrace;", b'{'),
        (b"rbrace;", b'}'),
        (b"lt;", b'<'),
        (b"gt;", b'>'),
        (b"LT;", b'<'),
        (b"GT;", b'>'),
        (b"grave;", b'`'),
        (b"lsquo;", b'"'),
        (b"rsquo;", b'"'),
        (b"ldquo;", b'"'),
        (b"rdquo;", b'"'),
    ];

    /// Named HTML character references the escapes read (case matters, as in
    /// HTML): whitespace, which stands for a non-ASCII byte unless it's
    /// ASCII, and the characters escapes and quotes are made of.
    const NAMED_REFERENCES: &[(&[u8], u8)] = &[
        (b"Tab;", b'\t'),
        (b"NewLine;", b'\n'),
        (b"nbsp;", 0xa0),
        (b"ensp;", 0xa0),
        (b"emsp;", 0xa0),
        (b"thinsp;", 0xa0),
        (b"hairsp;", 0xa0),
        (b"numsp;", 0xa0),
        (b"puncsp;", 0xa0),
        (b"MediumSpace;", 0xa0),
        (b"ZeroWidthSpace;", 0xa0),
        (b"NoBreak;", 0xa0),
        (b"NonBreakingSpace;", 0xa0),
        (b"ThinSpace;", 0xa0),
        (b"emsp13;", 0xa0),
        (b"emsp14;", 0xa0),
        (b"VeryThinSpace;", 0xa0),
        (b"ThickSpace;", 0xa0),
        (b"NegativeVeryThinSpace;", 0xa0),
        (b"NegativeThinSpace;", 0xa0),
        (b"NegativeMediumSpace;", 0xa0),
        (b"NegativeThickSpace;", 0xa0),
        (b"bsol;", b'\\'),
        (b"percnt;", b'%'),
        (b"amp;", b'&'),
        (b"AMP;", b'&'),
        (b"quot;", b'"'),
        (b"QUOT;", b'"'),
        (b"apos;", b'\''),
        // The legacy forms HTML reads without their `;`.
        (b"nbsp", 0xa0),
        (b"amp", b'&'),
        (b"AMP", b'&'),
        (b"quot", b'"'),
        (b"QUOT", b'"'),
    ];

    /// The length of the ANSI control sequence at `k` in `b`, or 0: a CSI
    /// (ESC, `[`, parameters, intermediates, a final byte), an OSC (ESC, `]`,
    /// up to a BEL or ESC `\`, within 256 bytes), or any other escape
    /// sequence (ESC, intermediates, a final byte). The ESC that opens it may
    /// be an escape that stands for one.
    fn control_len(b: &[u8], k: usize) -> usize {
        // At level 3, the 8-bit CSI (U+009B) opens one too, as ESC `[` does.
        let csi8 = strictest() && b.get(k..k + 2) == Some(&[0xc2, 0x9b]);
        // The ESC, raw or escaped.
        let intro = match escape_at(b, k) {
            _ if csi8 => 1,
            _ if b.get(k) == Some(&0x1b) => 1,
            (n, 0x1b) if n > 0 => n,
            _ => return 0,
        };
        // The ESC's last byte.
        let k1 = k + intro - 1;
        match b.get(k1 + 1) {
            Some(b'[') | Some(0x9b) if csi8 || b.get(k1 + 1) == Some(&b'[') => {
                let mut j = k1 + 2;
                while b.get(j).is_some_and(|c| (0x30..=0x3f).contains(c)) {
                    j += 1;
                }
                while b.get(j).is_some_and(|c| (0x20..=0x2f).contains(c)) {
                    // At level 5, a reference isn't taken as its intermediates
                    // and final byte.
                    if fifth() && b[j] == b'&' && escape_at(b, j).0 > 0 {
                        return 0;
                    }
                    j += 1;
                }
                match b.get(j) {
                    Some(c) if (0x40..=0x7e).contains(c) => j + 1 - k,
                    _ => 0,
                }
            }
            Some(b']') => {
                let bound = b.len().min(k1 + 256);
                // At level 3 its BEL or ESC `\\` may be escaped too, read
                // within the bound.
                let near = &b[..bound];
                let mut j = k1 + 2;
                while j < bound {
                    match b[j] {
                        0x07 => return j + 1 - k,
                        0x1b if b.get(j + 1) == Some(&b'\\') => return j + 2 - k,
                        b'\\' | b'%' | b'&' if strictest() => match escape_at(near, j) {
                            (0, _) => {}
                            (n, 0x07) => return j + n - k,
                            (n, 0x1b) => {
                                // Its `\\`: at level 4, the shortest escape for
                                // one, read on its own and not chained to what
                                // follows, or a raw one.
                                let at = j + n;
                                let reads = |l: usize| {
                                    at + l <= near.len()
                                        && escape_at(&near[..at + l], at) == (l, b'\\')
                                };
                                // A reference with its `;` if it has one. Ten
                                // bytes hold the longest escape for `\\`
                                // (`\\U` and eight hex digits).
                                let reference = near.get(at) == Some(&b'&');
                                // An ESC escaped more than once (`\\\\u001b`, JSON
                                // in JSON) has its `\\` escaped as deep: as many
                                // backslashes as the ESC, twice as many, or two
                                // to that many (up to 16), the longest that the
                                // run after it holds.
                                let depth = near[j..].iter().take_while(|&&c| c == b'\\').count();
                                let run = near[at..]
                                    .iter()
                                    .take(16)
                                    .take_while(|&&c| c == b'\\')
                                    .count();
                                let deep = match depth {
                                    // At level 5, an even run whole: it escapes
                                    // nothing after it.
                                    2..=8 if fifth() && run >= depth && run % 2 == 0 => Some(run),
                                    // At level 4, twice as many or two to that
                                    // many; at level 5, as many too.
                                    2..=8 => [
                                        if fifth() { depth } else { 2 * depth },
                                        2 * depth,
                                        1 << depth.min(5),
                                    ]
                                    .into_iter()
                                    .filter(|&l| l <= run)
                                    .max(),
                                    _ => None,
                                };
                                let after = match fourth() {
                                    true => deep
                                        .or_else(|| {
                                            (2..=10).find(|&l| {
                                                reference && reads(l) && near[at + l - 1] == b';'
                                            })
                                        })
                                        .or_else(|| (2..=10).find(|&l| reads(l)))
                                        .or_else(|| (near.get(at) == Some(&b'\\')).then_some(1))
                                        .unwrap_or(0),
                                    // At level 3, a raw `\\`, or an escape that
                                    // stands for one.
                                    false => match near.get(at) {
                                        Some(b'\\') => match escape_at(near, at) {
                                            (m, b'\\') if m > 1 => m,
                                            _ => 1,
                                        },
                                        _ => 0,
                                    },
                                };
                                if after > 0 {
                                    return j + n + after - k;
                                }
                                j += n;
                                continue;
                            }
                            (n, _) => {
                                j += n;
                                continue;
                            }
                        },
                        _ => {}
                    }
                    j += 1;
                }
                0
            }
            _ => {
                let mut j = k1 + 1;
                while b.get(j).is_some_and(|c| (0x20..=0x2f).contains(c)) {
                    // At level 5, as in a CSI, a reference isn't taken as
                    // intermediates and a final byte.
                    if fifth() && b[j] == b'&' && escape_at(b, j).0 > 0 {
                        return 0;
                    }
                    j += 1;
                }
                match b.get(j) {
                    Some(c) if (0x30..=0x7e).contains(c) => j + 1 - k,
                    _ => 0,
                }
            }
        }
    }

    /// The escape at `k` in `b`, if one starts there: its length and the
    /// byte it stands for; `(0, 0)` if none. A `%`, `\` or `&` starts one, and
    /// an escape that stands for one of them goes on with what follows it, at
    /// any depth, so an escape encoded over and over reads as the one it
    /// encodes.
    fn escape_at(b: &[u8], k: usize) -> (usize, u8) {
        let hex = |at: usize, n: usize| {
            b.get(at..at + n)
                .filter(|h| h.iter().all(u8::is_ascii_hexdigit))
                .and_then(|h| u32::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok())
        };
        // What follows a `%`, and what follows a `\`: the end and the byte.
        let percent = |at: usize| match hex(at, 2) {
            Some(v) => Some((at + 2, v as u8)),
            None if matches!(b.get(at), Some(b'u' | b'U')) => {
                hex(at + 1, 4).map(|v| (at + 5, v as u8))
            }
            None => None,
        };
        let backslash = |at: usize| match b.get(at) {
            // Rust's `Debug` form, `\u{1F600}`: one to six hex digits.
            Some(b'u') if b.get(at + 1) == Some(&b'{') => {
                let n = b[at + 2..]
                    .iter()
                    .take(6)
                    .take_while(|c| c.is_ascii_hexdigit())
                    .count();
                (n > 0 && b.get(at + 2 + n) == Some(&b'}'))
                    .then(|| hex(at + 2, n))
                    .flatten()
                    .map(|v| (at + 3 + n, if v < 0x80 { v as u8 } else { 0x80 }))
            }
            // At the third level, `\U` and eight hex digits.
            Some(b'U') if strictest() && hex(at + 1, 8).is_some() => {
                hex(at + 1, 8).map(|v| (at + 9, if v < 0x80 { v as u8 } else { 0x80 }))
            }
            Some(b'u' | b'U') => hex(at + 1, 4).map(|v| (at + 5, v as u8)),
            Some(b'x' | b'X') => hex(at + 1, 2).map(|v| (at + 3, v as u8)),
            // At level 3, `\\0` and three octal digits.
            Some(b'0')
                if strictest()
                    && b.get(at + 1..at + 4)
                        .is_some_and(|d| d.iter().all(|c| matches!(c, b'0'..=b'7'))) =>
            {
                let v = b[at + 1..at + 4]
                    .iter()
                    .fold(0u32, |v, c| v * 8 + u32::from(c - b'0'));
                Some((at + 4, v as u8))
            }
            Some(b'0'..=b'7') => {
                let n = b[at..]
                    .iter()
                    .take(3)
                    .take_while(|c| matches!(c, b'0'..=b'7'))
                    .count();
                let v = b[at..at + n]
                    .iter()
                    .fold(0u32, |v, c| v * 8 + u32::from(c - b'0'));
                Some((at + n, v as u8))
            }
            Some(b'n') => Some((at + 1, b'\n')),
            Some(b't') => Some((at + 1, b'\t')),
            Some(b'r') => Some((at + 1, b'\r')),
            Some(b'b') => Some((at + 1, 0x08)),
            Some(b'f') => Some((at + 1, 0x0c)),
            Some(b'v') => Some((at + 1, 0x0b)),
            Some(b'e') if stricter() => Some((at + 1, 0x1b)),
            Some(b'a') if fourth() => Some((at + 1, 0x07)),
            Some(b'E') if strictest() => Some((at + 1, 0x1b)),
            Some(&c) if c.is_ascii() => Some((at + 1, c)),
            _ => None,
        };
        // What follows a `&`: an HTML character reference, numeric (its `;`
        // optional, as browsers read it) or named.
        let entity = |at: usize| match b.get(at) {
            Some(b'#') => {
                let (radix, from) = match b.get(at + 1) {
                    Some(b'x' | b'X') => (16, at + 2),
                    _ => (10, at + 1),
                };
                // Leading zeros, then any number of digits; past seven, a
                // value above ASCII.
                let zeros = b
                    .get(from..)
                    .unwrap_or(&[])
                    .iter()
                    .take_while(|&&c| c == b'0')
                    .count();
                let digits = b.get(from + zeros..).unwrap_or(&[]);
                let n = digits
                    .iter()
                    .take_while(|c| match radix {
                        16 => c.is_ascii_hexdigit(),
                        _ => c.is_ascii_digit(),
                    })
                    .count();
                let v = match (zeros, n) {
                    // At the third level, `&#;` and `&#x;` read as a space.
                    (0, 0) if strictest() && b.get(from) == Some(&b';') => {
                        return Some((from + 1, b' '));
                    }
                    (0, 0) => return None,
                    (_, 0) => 0,
                    (_, 8..) => 0x80,
                    _ => {
                        u32::from_str_radix(std::str::from_utf8(&digits[..n]).ok()?, radix).ok()?
                    }
                };
                let to = from + zeros + n;
                let end = to + usize::from(b.get(to) == Some(&b';'));
                Some((end, if v < 0x80 { v as u8 } else { 0x80 }))
            }
            _ => NAMED_REFERENCES
                .iter()
                .chain(if strictest() { SYNTAX_REFERENCES } else { &[] })
                .find(|(name, _)| b.get(at..).is_some_and(|r| r.starts_with(name)))
                .map(|&(name, v)| (at + name.len(), v))
                .or_else(|| {
                    // Any other name with its `;` stands for a character
                    // above ASCII.
                    let r = b.get(at..)?;
                    let n = r
                        .iter()
                        .take(32)
                        .take_while(|c| c.is_ascii_alphanumeric())
                        .count();
                    let least = if strictest() { 1 } else { 2 };
                    (n >= least && r[0].is_ascii_alphabetic() && r.get(n) == Some(&b';'))
                        .then_some((at + n + 1, 0x80))
                }),
        };
        let first = match b.get(k) {
            Some(b'%') => percent(k + 1),
            Some(b'\\') => backslash(k + 1),
            Some(b'&') if stricter() => entity(k + 1),
            _ => None,
        };
        let Some((mut end, mut byte)) = first else {
            return (0, 0);
        };
        loop {
            let next = match byte {
                b'%' => percent(end),
                b'\\' => backslash(end),
                b'&' if stricter() => entity(end),
                _ => None,
            };
            match next {
                Some((e, v)) => (end, byte) = (e, v),
                None => return (end - k, byte),
            }
        }
    }

    /// Where a run of separators from `from` in `text` ends: whitespace of
    /// any kind, `+`, control sequences, and escapes that stand for either or
    /// for a byte of a non-ASCII character.
    fn past_separators(text: &str, from: usize) -> usize {
        let b = text.as_bytes();
        let mut k = from;
        while k < b.len() {
            let csi = if stricter() { control_len(b, k) } else { 0 };
            if csi > 0 {
                k += csi;
                continue;
            }
            // At level 5, an 8-bit CSI, or an ESC (raw, or escaped within 16
            // bytes) and its `[`, `(` or `)`, that opens no sequence.
            if fifth() {
                if b[k..].starts_with(&[0xc2, 0x9b]) {
                    k += 2;
                    continue;
                }
                let n = esc_len(&b[..(k + 16).min(b.len())], k);
                if n > 0 {
                    k += n + usize::from(matches!(b.get(k + n), Some(b'[' | b'(' | b')')));
                    // And escapes for the intermediate bytes it may take.
                    while let (m, v) = escape_at(&b[..(k + 16).min(b.len())], k)
                        && m > 0
                        && (0x20..=0x2f).contains(&v)
                    {
                        k += m;
                    }
                    continue;
                }
            }
            let (len, byte) = escape_at(b, k);
            if len > 0
                && (byte.is_ascii_whitespace() || matches!(byte, b'+' | 0x0b) || byte >= 0x80)
            {
                k += len;
                continue;
            }
            match text[k..].chars().next() {
                Some(c) if c.is_whitespace() || c == '+' => k += c.len_utf8(),
                _ => break,
            }
        }
        k
    }

    /// Whether `c` is a dash a viewer shows like `-`.
    pub(super) fn dash_like(c: char) -> bool {
        matches!(
            c,
            '-' | '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{fe63}' | '\u{ff0d}'
        )
    }

    /// Whether `c` is an arrow's head: `>` or a look-alike.
    pub(super) fn head_like(c: char) -> bool {
        matches!(c, '>' | '\u{ff1e}' | '\u{fe65}')
    }

    /// Whether `c` is an arrow that reads as `->`, or an arrow's head that
    /// isn't ASCII.
    pub(super) fn arrow_like(c: char) -> bool {
        matches!(
            c,
            '\u{2192}'
                | '\u{21d2}'
                | '\u{2794}'
                | '\u{279c}'
                | '\u{27a1}'
                | '\u{27f6}'
                | '\u{27f9}'
                | '\u{ffeb}'
        ) || (c != '>' && head_like(c))
    }

    /// The length of an arrow at `k` in `text` within `limit` bytes, or 0:
    /// dashes ([`dash_like`]) and space, any number, then a head
    /// ([`head_like`]) within 16 bytes of the last dash; `=` and a head; or
    /// one arrow character. A dash or head may be escaped.
    fn arrow_len(text: &str, k: usize, limit: usize) -> usize {
        let end = char_floor(text, k.saturating_add(limit));
        if k >= end || !text.is_char_boundary(k) {
            return 0;
        }
        let b = text.as_bytes();
        // The character at `at` and its length: an escape for an ASCII one,
        // read within the limit, or the character itself.
        let unit = |at: usize| -> Option<(char, usize)> {
            if at >= end {
                return None;
            }
            if matches!(b[at], b'&' | b'%' | b'\\') {
                if let Some((n, c)) = escaped_char(&b[..end], at, &ARROW_NAMES) {
                    return Some((c, n));
                }
                if let (n, v) = escape_at(&b[..end], at)
                    && n > 1
                    && v.is_ascii()
                {
                    return Some((char::from(v), n));
                }
            }
            text[at..end].chars().next().map(|c| (c, c.len_utf8()))
        };
        let (first, len) = match unit(k) {
            Some(u) => u,
            None => return 0,
        };
        match first {
            c if arrow_like(c) => return len,
            '=' => {
                return match unit(k + len) {
                    Some((c, n)) if head_like(c) => len + n,
                    _ => 0,
                };
            }
            c if dash_like(c) => {}
            _ => return 0,
        }
        // Where the last dash ends.
        let (mut at, mut dash_end) = (k + len, k + len);
        while let Some((c, n)) = unit(at) {
            if at > dash_end + 15 {
                return 0;
            }
            match c {
                _ if dash_like(c) => dash_end = at + n,
                ' ' | '\t' => {}
                _ if head_like(c) => return at + n - k,
                _ => return 0,
            }
            at += n;
        }
        0
    }

    /// The length of an ESC at `k` in `b`, raw or escaped, or 0.
    fn esc_len(b: &[u8], k: usize) -> usize {
        match escape_at(b, k) {
            _ if b.get(k) == Some(&0x1b) => 1,
            (n, 0x1b) if n > 0 => n,
            _ => 0,
        }
    }

    /// The length of a separator at `k` in `text`, within `limit` bytes, or
    /// 0: an arrow ([`arrow_len`]), `=`, `:`, or an escape for either.
    fn joint_len(text: &str, k: usize, limit: usize) -> usize {
        let b = text.as_bytes();
        match arrow_len(text, k, limit) {
            0 => match b.get(k) {
                Some(b'=' | b':') => 1,
                Some(b'%' | b'&' | b'\\') => match escape_at(&b[..(k + 16).min(b.len())], k) {
                    (n, b'=' | b':') if n > 0 => n,
                    _ => 0,
                },
                _ => 0,
            },
            n => n,
        }
    }

    /// At level 5, where the separator after a credential's name ending at
    /// `from` starts and its length, or `(from, 0)`. Between the two, within
    /// 64 bytes, may stand in any order the name's closing quote, closing
    /// brackets or an element's `/>`, indexes (`[…]`), `+`, space, and an
    /// ESC, raw or escaped, or a control sequence.
    fn decorated_separator(text: &str, from: usize) -> (usize, usize) {
        let b = text.as_bytes();
        let bound = char_floor(text, from + 65);
        let mut k = from;
        while k < bound {
            let len = joint_len(text, k, bound - k);
            if len > 0 {
                return (k, len);
            }
            k += match b[k] {
                b'"' | b'\'' | b']' | b'>' | b')' | b'}' | b'+' | b' ' | b'\t' => 1,
                b'/' if b.get(k + 1) == Some(&b'>') => 2,
                b'[' => match (k + 1..bound)
                    .find(|&j| matches!(b[j], b']' | b'\n' | b'\r'))
                    .filter(|&j| b[j] == b']')
                {
                    Some(close) => close + 1 - k,
                    None => break,
                },
                // An 8-bit CSI that opens no sequence, with what follows it.
                0xc2 if b.get(k + 1) == Some(&0x9b) => no_sequence(text, k + 2, bound) - k,
                // An escape is read within the bound.
                _ => match esc_len(&b[..bound], k) {
                    0 => break,
                    // An ESC may open a control sequence, unless a separator
                    // stands in it; then, or with none, it's one on its own,
                    // with what follows it.
                    n => match control_len(b, k) {
                        c if c > 0
                            && !(k + n..(k + c).min(bound))
                                .any(|p| joint_len(text, p, bound - p) > 0) =>
                        {
                            c
                        }
                        _ => no_sequence(text, k + n, bound) - k,
                    },
                },
            };
        }
        (from, 0)
    }

    /// After an ESC or 8-bit CSI at `from` in `text` that opens no control
    /// sequence, where what a viewer may take with it ends: an introducer
    /// (`[`, `(`, `)`), then parameter and intermediate bytes, escaped or
    /// not, and escapes for space, up to a separator or another ESC, within
    /// `bound`.
    fn no_sequence(text: &str, from: usize, bound: usize) -> usize {
        let b = text.as_bytes();
        let mut q = from;
        if q < bound && matches!(b[q], b'[' | b'(' | b')') {
            q += 1;
        }
        while q < bound && joint_len(text, q, bound - q) == 0 && esc_len(&b[..bound], q) == 0 {
            q += match escape_at(&b[..bound], q) {
                // An escape for space or for such a byte.
                (n, v)
                    if n > 0
                        && (v.is_ascii_whitespace() || v == 0xa0 || (0x20..=0x3f).contains(&v)) =>
                {
                    n
                }
                _ if (0x20..=0x3f).contains(&b[q]) => 1,
                _ => break,
            };
        }
        q
    }

    /// `at`, or the end of `text` if it's past it, moved back to the start
    /// of the character it falls in.
    fn char_floor(text: &str, at: usize) -> usize {
        let mut at = at.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    }

    /// One reading of [`secret_cuts`].
    /// `joins`, at level 3, marks where a control sequence was taken out of
    /// `text`.
    fn secret_cuts_of(text: &str, joins: &[bool]) -> Vec<(usize, usize)> {
        let b = text.as_bytes();
        // Where an unquoted value ends, remembered (the last search's start and
        // answer), since values are read again from their start (below).
        let last = std::cell::Cell::new((usize::MAX, 0));
        // The last `Bearer` token's start and end, the same way.
        let last_token = std::cell::Cell::new((usize::MAX, 0));
        let stop = |from: usize| {
            let (start, at) = last.get();
            if start <= from && from <= at {
                return at;
            }
            let at = (from..b.len())
                .find(|&k| {
                    b[k].is_ascii_whitespace()
                        || matches!(b[k], b'&' | b';' | b',' | b'"' | b'\'' | b')')
                })
                .unwrap_or(b.len());
            last.set((from, at));
            at
        };
        // Byte ranges to replace, in order; every bound is next to ASCII, so
        // each is a char boundary.
        let mut cuts: Vec<(usize, usize)> = Vec::new();
        // Cuts come in order of their start; one inside the last widens it.
        let mut cut = |from: usize, to: usize| match cuts.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => cuts.push((from, to)),
        };
        let mut i = 0;
        // Where the value being read again starts: a word starts there even
        // after `%3D` (`key%3DAuthorization: <secret>`).
        let mut value_at = usize::MAX;
        // At level 2, a word may also start among a hex reference's first
        // digits, or right after them: without its `;`, the reference may
        // have taken the first letters of a name.
        let mut in_hex = vec![false; if stricter() { b.len() + 1 } else { 0 }];
        if stricter() {
            for k in 1..b.len() {
                if b[k - 1] == b'#' && matches!(b[k], b'x' | b'X') {
                    let from = k + 1 + b[k + 1..].iter().take_while(|&&c| c == b'0').count();
                    let digits = b[from..]
                        .iter()
                        .take(7)
                        .take_while(|c| c.is_ascii_hexdigit())
                        .count();
                    // After its first digit, through the one after its last; in a run
                    // of zeros, only at its end.
                    if from + digits > k + 1 {
                        in_hex[from.max(k + 2)..=from + digits].fill(true);
                    }
                }
            }
        }
        // At level 3, a `bearer` inside a word starts one too, read only as
        // `bearer`: at its run's end, or glued on where a control sequence
        // was taken out.
        let mut bearer_at = vec![false; if strictest() { b.len() + 1 } else { 0 }];
        if strictest() {
            let mut from = 0;
            while let Some(at) = find_ci_bytes(&b[from..], b"bearer") {
                bearer_at[from + at] = true;
                from += at + 1;
            }
        }
        // The end of the run of a name's characters the last word read was in.
        let mut run = (0, 0);
        while i < b.len() {
            let at_word = i == 0
                || i == value_at
                || !name_char(b[i - 1])
                || in_hex.get(i).copied().unwrap_or(false);
            let inside = !at_word && bearer_at.get(i).copied().unwrap_or(false);
            if !(at_word || inside) || !name_char(b[i]) {
                i += 1;
                continue;
            }
            // Each run's end is found once.
            let name_end = match run.0 <= i && i < run.1 {
                true => run.1,
                false => (i..b.len()).find(|&j| !name_char(b[j])).unwrap_or(b.len()),
            };
            run = (i, name_end);
            // At level 5, a name glued to an arrow ([`arrow_len`]) leaves
            // its dashes to it.
            let name_end = match fifth() {
                true => {
                    // Its dashes, within 64 bytes, so each word reads back a
                    // bounded way.
                    let mut dashes = name_end;
                    while dashes > i + 1 && dashes + 64 > name_end && b[dashes - 1] == b'-' {
                        dashes -= 1;
                    }
                    match dashes < name_end && arrow_len(text, dashes, 64) > 0 {
                        true => dashes,
                        false => name_end,
                    }
                }
                false => name_end,
            };
            // At level 3, a word that ends in `bearer` is read from there, as
            // `Bearer` and its token.
            if strictest()
                && !inside
                && name_end > i + 6
                && bearer_at.get(name_end - 6) == Some(&true)
            {
                i = name_end - 6;
                continue;
            }
            if inside && name_end != i + 6 && joins.get(i + 6) != Some(&true) {
                i = (i + 1..name_end)
                    .find(|&k| bearer_at[k] || in_hex.get(k).copied().unwrap_or(false))
                    .unwrap_or(name_end);
                continue;
            }
            if b[i..].starts_with(b"lsk_") || b[i..].starts_with(b"lsf_") {
                cut(i, name_end);
                if !super::more_part(&text[i..name_end])
                    && !super::tagged_pass_name(&text[i..name_end])
                {
                    i = name_end;
                    continue;
                }
            }
            // At level 4, a name glued to `->` leaves its `-` to the arrow.
            let name_end = match fourth()
                && !fifth()
                && name_end > i + 1
                && b[name_end - 1] == b'-'
                && b.get(name_end) == Some(&b'>')
            {
                true => name_end - 1,
                false => name_end,
            };
            let word = &b[i..name_end];
            // At level 3, a word that starts with `bearer` and a control
            // sequence (taken out) has its token right after them.
            let glued = strictest()
                && word.len() > 6
                && word[..6].eq_ignore_ascii_case(b"bearer")
                && joins.get(i + 6) == Some(&true);
            // In the strict reading, any run of separators stands before the
            // token ([`past_separators`]).
            let token_at = || match strict() {
                _ if glued => Some(i + 6),
                true => {
                    let mut k = past_separators(text, name_end);
                    // At level 5, an arrow may stand among them.
                    let arrow = if fifth() { arrow_len(text, k, 64) } else { 0 };
                    if arrow > 0 {
                        k = past_separators(text, k + arrow);
                    }
                    // At level 3, a `:` or `=` may stand among them too, and
                    // a quote or bracket may follow the word straight on.
                    if strictest() {
                        // So may empty quotes.
                        while matches!(b.get(k), Some(b':' | b'='))
                            || b[k.min(b.len())..].starts_with(b"\"\"")
                            || b[k.min(b.len())..].starts_with(b"''")
                        {
                            k += if matches!(b[k], b':' | b'=') { 1 } else { 2 };
                            k = past_separators(text, k);
                        }
                        if k == name_end
                            && matches!(b.get(k), Some(b'"' | b'\'' | b'(' | b'<' | b'{' | b'['))
                        {
                            return Some(k);
                        }
                    }
                    Some(k).filter(|&k| k > name_end)
                }
                false => b
                    .get(name_end)
                    .is_some_and(|c| c.is_ascii_whitespace())
                    .then(|| skip_space(b, name_end)),
            };
            if (glued || word.eq_ignore_ascii_case(b"bearer"))
                && let Some(start) = token_at()
            {
                let token_end = |from: usize| {
                    (from..b.len())
                        .find(|&j| !token_char(b[j]))
                        .unwrap_or(b.len())
                };
                // At level 2, the bracketed group opening at `k`: where it
                // ends, at its matching `]`, or with none at the line's end or
                // 64 bytes on; and whether it closed.
                let group_end = |k: usize| {
                    let bound = char_floor(text, k + 65);
                    let mut depth = 0usize;
                    for (j, &c) in b.iter().enumerate().take(bound).skip(k) {
                        match c {
                            b'[' => depth += 1,
                            b']' => {
                                depth -= 1;
                                if depth == 0 {
                                    return (j + 1, true);
                                }
                            }
                            b'\n' | b'\r' => return (j, false),
                            _ => {}
                        }
                    }
                    (bound, false)
                };
                // A token that starts inside the last one ends where it did, or
                // later (the strict reading may start one inside another), so
                // each byte is read a bounded number of times.
                let (last_start, last_end) = last_token.get();
                let end = match last_start <= start && start < last_end {
                    true => last_end,
                    false => {
                        // In the strict reading, a quoted token, its quote raw
                        // or escaped, runs to the same quote or the next space.
                        let quote = match stricter() {
                            true => match b.get(start).copied().unwrap_or(0) {
                                0 if start >= b.len() => None,
                                q @ (b'"' | b'\'') => Some((1, q)),
                                _ => Some(escape_at(b, start))
                                    .filter(|&(n, q)| n > 0 && matches!(q, b'"' | b'\'')),
                            },
                            false => None,
                        };
                        // At level 3, `(`, `<` and `{` open a group that runs
                        // to its closer within 64 bytes and the line, or with
                        // none to the next space.
                        let closer = match b.get(start) {
                            Some(b'(') if strictest() => b')',
                            Some(b'<') if strictest() => b'>',
                            Some(b'{') if strictest() => b'}',
                            _ => 0,
                        };
                        let to_space = |from: usize| {
                            (from..b.len())
                                .find(|&j| b[j].is_ascii_whitespace())
                                .unwrap_or(b.len())
                        };
                        let mut end = match quote {
                            _ if closer > 0 => {
                                let bound = char_floor(text, start + 65);
                                match (start + 1..bound)
                                    .find(|&j| matches!(b[j], b'\n' | b'\r') || b[j] == closer)
                                {
                                    Some(j) if b[j] == closer => token_end(j + 1),
                                    _ => to_space(start),
                                }
                            }
                            Some((n, q)) => {
                                // A raw quote ends at the same raw quote, an
                                // escaped one at an escape that stands for it.
                                let raw = n == 1 && b[start] == q;
                                let mut k = start + n;
                                let mut close = 0;
                                while k < b.len() && !b[k].is_ascii_whitespace() {
                                    if raw && b[k] == q {
                                        close = 1;
                                        break;
                                    }
                                    // A bracketed group inside it, as below.
                                    if b[k] == b'[' {
                                        k = group_end(k).0;
                                        continue;
                                    }
                                    match escape_at(b, k) {
                                        (0, _) => k += 1,
                                        (n, v) if !raw && v == q => {
                                            close = n;
                                            break;
                                        }
                                        (n, _) => k += n,
                                    }
                                }
                                // At level 3, a raw quote stopped by a space
                                // runs on to its closing quote within 128
                                // bytes and the line.
                                if strictest() && raw && close == 0 && k < b.len() {
                                    let bound = char_floor(text, start + 129);
                                    if let Some(j) = (k..bound)
                                        .find(|&j| matches!(b[j], b'\n' | b'\r') || b[j] == q)
                                        .filter(|&j| b[j] == q)
                                    {
                                        k = j;
                                        close = 1;
                                    }
                                }
                                match k == start + n {
                                    // An empty one is read as a plain token.
                                    true => token_end(start),
                                    // The token goes on past its closing quote.
                                    false if close > 0 => token_end(k + close),
                                    false => k,
                                }
                            }
                            None => token_end(start),
                        };
                        // In the strict reading, a bracketed group doesn't end
                        // it: it runs to the group's `]`, or with none to the
                        // next space; at level 2, spaces and all, within 64
                        // bytes and the line, and with none to that bound.
                        // At level 2, groups nest, and a stray `]` doesn't end it.
                        while stricter() && matches!(b.get(end), Some(b'[' | b']')) {
                            if b[end] == b']' {
                                end = token_end(end + 1);
                                continue;
                            }
                            let (close, closed) = group_end(end);
                            end = close;
                            if !closed {
                                break;
                            }
                            end = token_end(end);
                        }
                        while strict() && !stricter() && b.get(end) == Some(&b'[') {
                            let close = (end + 1..b.len())
                                .find(|&j| b[j] == b']' || b[j].is_ascii_whitespace())
                                .unwrap_or(b.len());
                            if b.get(close) != Some(&b']') {
                                end = close;
                                break;
                            }
                            end = token_end(close + 1);
                        }
                        last_token.set((start, end));
                        end
                    }
                };
                if end > start {
                    cut(start, end);
                }
                // The token is read again from its start, so a credential's
                // name inside it (`Bearer %3Apassword: "…"`) still has its own
                // value hidden.
                i = start.max(i + 1);
                continue;
            }
            // At level 5, a credential's name may be decorated before its
            // separator ([`decorated_separator`]).
            let (sep, sep_len) = match fifth() {
                true if credential(&text[i..name_end]) => decorated_separator(text, name_end),
                true => (name_end, 0),
                false => {
                    // The name's closing quote (`"x-api-key": …`), then the separator,
                    // with any space around it.
                    let mut sep = name_end;
                    // At level 4, indexes after the name (`token[0]`, `token[a][b]`),
                    // within 64 bytes of it, are part of it.
                    if fourth() {
                        let bound = char_floor(text, sep + 65);
                        while b.get(sep) == Some(&b'[') {
                            match (sep + 1..bound)
                                .find(|&j| matches!(b[j], b']' | b'\n' | b'\r'))
                                .filter(|&j| b[j] == b']')
                            {
                                Some(close) => sep = close + 1,
                                None => break,
                            }
                        }
                    }
                    // At level 2, with space before it (`"token ": …`); at level 4,
                    // `+` too, as a query writes a space.
                    if stricter() {
                        sep = skip_space(b, sep);
                    }
                    while fourth() && b.get(sep) == Some(&b'+') {
                        sep = skip_space(b, sep + 1);
                    }
                    // At level 4, closing brackets in its place (`[token]: …`), or
                    // an element's `/>`.
                    if matches!(b.get(sep), Some(b'"' | b'\'')) {
                        sep += 1;
                    } else if fourth() {
                        if b.get(sep) == Some(&b'/') && b.get(sep + 1) == Some(&b'>') {
                            sep += 1;
                        }
                        while matches!(b.get(sep), Some(b']' | b'>' | b')' | b'}')) {
                            sep += 1;
                        }
                    }
                    sep = skip_space(b, sep);
                    // `=`, `:`, or a URL-encoded `%3D` / `%3A`; at level 4, `->` too.
                    let sep_len = match b.get(sep) {
                        Some(b'=' | b':') => 1,
                        Some(b'-') if fourth() && b.get(sep + 1) == Some(&b'>') => 2,
                        Some(b'%')
                            if b.get(sep + 1) == Some(&b'3')
                                && matches!(b.get(sep + 2), Some(b'D' | b'd' | b'A' | b'a')) =>
                        {
                            3
                        }
                        _ => 0,
                    };
                    (sep, sep_len)
                }
            };
            if sep_len > 0 && credential(&text[i..name_end]) {
                // At level 5, control sequences and escapes for space may
                // stand before the value too.
                let mut j = match fifth() {
                    true => past_separators(text, sep + sep_len),
                    false => skip_space(b, sep + sep_len),
                };
                // At level 5, an arrow there is a separator too, not the value.
                if fifth() {
                    let arrow = arrow_len(text, j, 256);
                    if arrow > 0 {
                        j = past_separators(text, j + arrow);
                    }
                }
                if fourth() {
                    // `=>` is one separator.
                    if b[sep] == b'=' && b.get(j) == Some(&b'>') && j == sep + 1 {
                        j = skip_space(b, j + 1);
                    }
                    // The name's own closing quote, then a separator, or a
                    // second separator, after the first: the value follows.
                    let mut at = j;
                    if matches!(b.get(at), Some(b'"' | b'\''))
                        && matches!(b.get(skip_space(b, at + 1)), Some(b':' | b'='))
                    {
                        at = skip_space(b, at + 1);
                    }
                    if matches!(b.get(at), Some(b':' | b'=')) {
                        let arrow = b[at] == b'=' && b.get(at + 1) == Some(&b'>');
                        j = skip_space(b, at + 1 + usize::from(arrow));
                    }
                }
                // A `Debug` form's `Some("…")`: the quoted value inside.
                if b[j..].starts_with(b"Some(")
                    && matches!(b.get(skip_space(b, j + 5)), Some(b'"' | b'\''))
                {
                    j = skip_space(b, j + 5);
                }
                let (j, end) = match b.get(j) {
                    // A quoted value runs to its closing quote, past escaped
                    // ones (`"a\"b"`).
                    Some(&q @ (b'"' | b'\'')) => {
                        let from = j + 1;
                        let mut to = from;
                        while to < b.len() && b[to] != q {
                            to += if b[to] == b'\\' { 2 } else { 1 };
                        }
                        let to = to.min(b.len());
                        // At level 4, an empty one with the value straight
                        // after it: that value.
                        match fourth() && to == from && b.get(to + 1).is_some_and(|&c| name_char(c))
                        {
                            true => (to + 1, stop(to + 1)),
                            false => (from, to),
                        }
                    }
                    _ => {
                        let mut end = stop(j);
                        // At level 5, an OSC's body with its ESC missing runs
                        // on, with the value after its terminator, to the next
                        // space within 256 bytes.
                        if fifth()
                            && b.get(j) == Some(&b']')
                            && b.get(j + 1).is_some_and(u8::is_ascii_digit)
                        {
                            let bound = char_floor(text, j + 256);
                            end = (j..bound)
                                .find(|&t| b[t].is_ascii_whitespace())
                                .unwrap_or(bound);
                        }
                        // `Authorization: <scheme> <credentials>`, whatever
                        // the scheme (`Bearer`, `Basic`, `token`): both go.
                        let scheme = &b[j..end];
                        let authorization = word.len() >= 13
                            && word[word.len() - 13..].eq_ignore_ascii_case(b"authorization");
                        if (authorization
                            || scheme.eq_ignore_ascii_case(b"bearer")
                            || scheme.eq_ignore_ascii_case(b"basic"))
                            && !scheme.is_empty()
                            && scheme
                                .iter()
                                .all(|c| c.is_ascii_alphanumeric() || *c == b'-')
                            && b.get(end).is_some_and(|c| c.is_ascii_whitespace())
                        {
                            let next = skip_space(b, end);
                            if next < b.len() {
                                end = stop(next);
                            }
                        }
                        (j, end)
                    }
                };
                if end > j {
                    cut(j, end);
                }
                // A value is read again from its start, so a credential's name
                // inside it keeps its own value hidden: a quoted value's closing
                // quote may open the next field's (`password: Some("username:
                // "<secret>"`), and an unquoted one may be a name glued on
                // (`pass:token: <secret>`). Each value's end is searched once
                // (`stop` remembers it), and a quoted one ends at the next quote
                // of its kind, so the reading stays linear.
                // After `%3D` or `%3A`, from its `3`: that's where a word starts
                // when the value isn't read again (`Bearer pass%3Authorization:`
                // has `3Authorization`).
                i = match b[sep] {
                    b'%' => sep + 1,
                    _ => j,
                }
                .max(i + 1);
                value_at = i;
                continue;
            }
            // The next word starts at the name's end, or at level 2 may start
            // inside it (`in_hex`), or at level 3 at a `bearer` in it.
            i = (i + 1..name_end)
                .find(|&k| {
                    in_hex.get(k).copied().unwrap_or(false)
                        || bearer_at.get(k).copied().unwrap_or(false)
                })
                .unwrap_or(name_end);
        }
        cuts
    }

    /// The first index at or after `from` that isn't ASCII whitespace.
    fn skip_space(b: &[u8], from: usize) -> usize {
        (from..b.len())
            .find(|&k| !b[k].is_ascii_whitespace())
            .unwrap_or(b.len())
    }

    fn find_ci_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|w| w.eq_ignore_ascii_case(needle))
    }

    /// Hides runs of 32+ hex digits and of exactly 32 base32 characters.
    fn hide_runs(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut word = String::new();
        let flush = |word: &mut String, out: &mut String| {
            let hex = word.len() >= 32 && word.bytes().all(|b| b.is_ascii_hexdigit());
            let base32 = word.len() == 32
                && word
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || (b'2'..=b'7').contains(&b));
            if hex || base32 {
                out.push_str(crate::HIDDEN);
            } else {
                out.push_str(word);
            }
            word.clear();
        };
        for c in text.chars() {
            if c.is_ascii_alphanumeric() {
                word.push(c);
            } else {
                flush(&mut word, &mut out);
                out.push(c);
            }
        }
        flush(&mut word, &mut out);
        out
    }
}

/// A reading by credential names (X-logscrub-anchored): the value after a
/// name and what sets the two apart, and the run before a tracker's announce
/// path. [`scrub_text`] merges what it hides with [`only_more`].
mod named {
    use super::{CREDENTIAL_NAMES, CREDENTIAL_PARTS, MORE_PARTS, REDACTED};

    /// How far past a name its value may start, in bytes; a control
    /// sequence counts whole. Past it, once a separator is seen, the next
    /// run of a value's characters is the value.
    const REACH: usize = 64;
    /// The longest run of a sequence's intermediates read.
    const SEQUENCE: usize = 256;
    /// The longest name read.
    const NAME: usize = 64;
    /// What [`escape`] gives for a percent escape of a byte that isn't
    /// part of a character: a byte of a value's data.
    const BYTE: u32 = 0x11_0000;

    /// `text` with each value this reading finds replaced by [`REDACTED`],
    /// or `None` when it finds none.
    pub(super) fn cut(text: &str) -> Option<String> {
        READING.set(READING.get().wrapping_add(1));
        let b = text.as_bytes();
        let mut cuts = Vec::new();
        if b.iter().any(|&c| may_part(c)) {
            values(b, &mut cuts);
        }
        if b.contains(&b'/') {
            tracker_runs(b, &mut cuts);
        }
        if cuts.is_empty() {
            return None;
        }
        cuts.sort_unstable();
        let mut out = String::with_capacity(text.len());
        let mut copied = 0;
        for (from, to) in cuts {
            let from = from.max(copied);
            if from >= to {
                continue;
            }
            out.push_str(&text[copied..from]);
            out.push_str(REDACTED);
            copied = to;
        }
        out.push_str(&text[copied..]);
        Some(out)
    }

    /// Whether `c` may stand between a name and its value as a separator, or
    /// start something that does: no line without one holds a value here.
    fn may_part(c: u8) -> bool {
        matches!(c, b'=' | b':' | b'>' | b'\\' | b'%' | b'&' | 0x7f | 0x80..)
            || (c < 0x20 && c != b'\t')
    }

    fn name_char(c: u8) -> bool {
        c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')
    }

    /// `name` (lower case) is a credential's, as [`super::credential`] has it.
    fn credential(name: &[u8]) -> bool {
        // A dash or underscore after it may start what sets it apart.
        let end = name
            .iter()
            .rposition(|&c| !matches!(c, b'-' | b'_'))
            .map_or(0, |p| p + 1);
        let Ok(name) = std::str::from_utf8(&name[..end]) else {
            return false;
        };
        CREDENTIAL_NAMES.contains(&name)
            || CREDENTIAL_PARTS
                .iter()
                .chain(MORE_PARTS)
                .any(|p| name.contains(p))
    }

    /// Whether `name`, or what follows any of `bounds` in it, is a
    /// credential's name.
    fn named(name: &[u8], bounds: &[usize]) -> bool {
        // A part anywhere in what follows a bound is a part anywhere in the
        // whole name, so after a bound only a whole name is looked for. The
        // end is the same for every one of them.
        let end = name
            .iter()
            .rposition(|&c| !matches!(c, b'-' | b'_'))
            .map_or(0, |p| p + 1);
        credential(name)
            || bounds.iter().any(|&at| {
                at < end
                    && end - at <= LONGEST_NAME
                    && std::str::from_utf8(&name[at..end])
                        .is_ok_and(|n| CREDENTIAL_NAMES.contains(&n))
            })
    }

    /// The longest of [`CREDENTIAL_NAMES`].
    const LONGEST_NAME: usize = {
        let mut i = 0;
        let mut most = 0;
        while i < CREDENTIAL_NAMES.len() {
            if CREDENTIAL_NAMES[i].len() > most {
                most = CREDENTIAL_NAMES[i].len();
            }
            i += 1;
        }
        most
    };

    /// A character a viewer doesn't show.
    fn unseen(c: char) -> bool {
        super::wide::invisible(c) || matches!(c, '\u{fff9}'..='\u{fffb}')
    }

    /// A control character, other than the tab and line breaks.
    fn control(c: u32) -> bool {
        (c < 0x20 && !matches!(c, 0x09 | 0x0a | 0x0d)) || (0x7f..=0x9f).contains(&c)
    }

    fn hex(b: &[u8], at: usize, min: usize, max: usize) -> Option<(usize, u32)> {
        let n = b
            .get(at..)?
            .iter()
            .take(max)
            .take_while(|c| c.is_ascii_hexdigit())
            .count();
        if n < min {
            return None;
        }
        let v = u32::from_str_radix(std::str::from_utf8(&b[at..at + n]).ok()?, 16).ok()?;
        Some((n, v))
    }

    /// The escape at `k`, if one starts there: its length and the character
    /// it stands for. A backslash escape, a percent escape or a reference;
    /// one that stands for a backslash, `%` or `&` goes on with what follows
    /// it, at any depth, so an escape written over and over reads as the one
    /// it writes.
    pub(super) fn escape(b: &[u8], k: usize) -> Option<(usize, u32)> {
        let (mut len, mut v) = body(b, k + 1, *b.get(k)?)?;
        len += 1;
        while let Some(intro) = u8::try_from(v)
            .ok()
            .filter(|c| matches!(c, b'\\' | b'%' | b'&'))
        {
            match body(b, k + len, intro) {
                // An encoded `&` goes on only into a reference it knows, so a
                // word after it isn't taken for one's name.
                Some((_, 0xfffd)) if intro == b'&' => break,
                Some((n, w)) => {
                    len += n;
                    v = w;
                }
                None => break,
            }
        }
        Some((len, v))
    }

    /// What follows an escape's first character `intro` at `at`: its length
    /// and the character the escape stands for.
    fn body(b: &[u8], at: usize, intro: u8) -> Option<(usize, u32)> {
        match intro {
            b'\\' => match *b.get(at)? {
                b'u' if b.get(at + 1) == Some(&b'{') => hex(b, at + 2, 1, 6)
                    .filter(|&(h, _)| b.get(at + 2 + h) == Some(&b'}'))
                    .map(|(h, v)| (h + 3, v)),
                b'u' => hex(b, at + 1, 4, 4).map(|(h, v)| (h + 1, v)),
                b'U' => hex(b, at + 1, 8, 8).map(|(h, v)| (h + 1, v)),
                b'x' => hex(b, at + 1, 1, 2).map(|(h, v)| (h + 1, v)),
                b'0'..=b'7' => {
                    let d = b[at..]
                        .iter()
                        .take(3)
                        .take_while(|c| (b'0'..=b'7').contains(c))
                        .count();
                    u32::from_str_radix(std::str::from_utf8(&b[at..at + d]).ok()?, 8)
                        .ok()
                        .map(|v| (d, v))
                }
                b'e' | b'E' => Some((1, 0x1b)),
                b'a' => Some((1, 0x07)),
                b'b' => Some((1, 0x08)),
                b't' => Some((1, 0x09)),
                b'n' => Some((1, 0x0a)),
                b'v' => Some((1, 0x0b)),
                b'f' => Some((1, 0x0c)),
                b'r' => Some((1, 0x0d)),
                c if c.is_ascii_punctuation() || c == b' ' => Some((1, u32::from(c))),
                _ => None,
            },
            b'%' => match b.get(at) {
                Some(b'u' | b'U') => hex(b, at + 1, 4, 4).map(|(_, v)| (5, v)),
                _ => {
                    let (_, lead) = hex(b, at, 2, 2)?;
                    if lead < 0x80 {
                        return Some((2, lead));
                    }
                    // The percent escapes of one character's UTF-8 bytes, or
                    // a byte of a value's data.
                    let n = match lead {
                        0xc2..=0xdf => 2,
                        0xe0..=0xef => 3,
                        0xf0..=0xf4 => 4,
                        _ => return Some((2, BYTE)),
                    };
                    let mut bytes = vec![u8::try_from(lead).ok()?];
                    for i in 1..n {
                        match (b.get(at + 3 * i - 1), hex(b, at + 3 * i, 2, 2)) {
                            (Some(b'%'), Some((_, c))) => bytes.push(u8::try_from(c).ok()?),
                            _ => return Some((2, BYTE)),
                        }
                    }
                    match std::str::from_utf8(&bytes)
                        .ok()
                        .and_then(|s| s.chars().next())
                    {
                        Some(c) => Some((3 * n - 1, u32::from(c))),
                        None => Some((2, BYTE)),
                    }
                }
            },
            b'&' => reference(b, at),
            _ => None,
        }
    }

    /// The reference body at `at` (after its `&`): its length and the
    /// character it stands for (U+FFFD for a name not listed).
    fn reference(b: &[u8], at: usize) -> Option<(usize, u32)> {
        let semi = |n: usize| usize::from(b.get(at + n) == Some(&b';'));
        if b.get(at) == Some(&b'#') {
            let (n, v) = match b.get(at + 1) {
                Some(b'x' | b'X') => hex(b, at + 2, 1, 6).map(|(n, v)| (n + 2, v))?,
                _ => {
                    let d = b[at + 1..]
                        .iter()
                        .take(7)
                        .take_while(|c| c.is_ascii_digit())
                        .count();
                    if d == 0 {
                        return None;
                    }
                    let v = std::str::from_utf8(&b[at + 1..at + 1 + d])
                        .ok()?
                        .parse()
                        .ok()?;
                    (d + 1, v)
                }
            };
            return Some((n + semi(n), v));
        }
        let n = b
            .get(at..)?
            .iter()
            .take(32)
            .take_while(|c| c.is_ascii_alphanumeric())
            .count();
        let name = &b[at..at + n];
        let known: Option<u32> = match name {
            b"lt" | b"LT" => Some(0x3c),
            b"gt" | b"GT" => Some(0x3e),
            b"quot" | b"QUOT" => Some(0x22),
            b"apos" => Some(0x27),
            b"amp" | b"AMP" => Some(0x26),
            b"bsol" => Some(0x5c),
            b"percnt" => Some(0x25),
            b"Tab" => Some(0x09),
            b"NewLine" => Some(0x0a),
            b"nbsp" | b"NBSP" | b"NonBreakingSpace" => Some(0xa0),
            b"ensp" => Some(0x2002),
            b"emsp" => Some(0x2003),
            b"thinsp" => Some(0x2009),
            b"shy" => Some(0xad),
            b"ZeroWidthSpace" => Some(0x200b),
            b"zwnj" => Some(0x200c),
            b"zwj" => Some(0x200d),
            b"lrm" => Some(0x200e),
            b"rlm" => Some(0x200f),
            b"NoBreak" => Some(0x2060),
            _ => None,
        };
        match (semi(n), known) {
            (1, _) if n >= 2 => Some((n + 1, known.unwrap_or(0xfffd))),
            // The legacy forms read without their `;`.
            (_, Some(v @ (0x3c | 0x3e | 0x22 | 0x26 | 0xa0))) => Some((n, v)),
            _ => None,
        }
    }

    thread_local! {
        /// The reading an OSC's end was last looked for in, and a range of
        /// its text where no OSC ends.
        static OSC_CLEAR: std::cell::Cell<(u64, usize, usize)> = const { std::cell::Cell::new((0, 0, 0)) };
        /// The reading a value's character was last looked for in, and a
        /// range of its text that holds none.
        static NEXT_CONTENT: std::cell::Cell<(u64, usize, usize)> = const { std::cell::Cell::new((0, 0, 0)) };
        /// Counts calls of [`cut`], so a range found in one text is never
        /// used in another.
        static READING: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// The ESC at `k`, raw or written as an escape, or the 8-bit CSI: its
    /// length, and whether it opens a CSI already.
    fn esc(b: &[u8], k: usize) -> Option<(usize, Opens)> {
        match b[k] {
            0x1b => Some((1, Opens::Esc)),
            0xc2 => match b.get(k + 1) {
                Some(0x9b) => Some((2, Opens::Csi)),
                // The 8-bit openings of OSC, DCS, SOS, PM and APC, read to
                // their end as an OSC is.
                Some(0x9d | 0x90 | 0x98 | 0x9e | 0x9f) => Some((2, Opens::Text)),
                _ => None,
            },
            _ => escape(b, k)
                .filter(|&(_, v)| v == 0x1b)
                .map(|(n, _)| (n, Opens::Esc)),
        }
    }

    /// What an opening found by [`esc`] opens: an escape sequence (what
    /// follows says which), a CSI, or a string read to its end.
    #[derive(Clone, Copy, PartialEq)]
    enum Opens {
        Esc,
        Csi,
        Text,
    }

    /// The length of the control sequence at `k`, or 0: its ESC, and for a
    /// CSI its parameters, intermediates and final byte, or for an OSC its
    /// body up to a BEL or ESC `\`, however long (with no end at all, its
    /// opening alone). Any other sequence is read as its ESC, intermediates
    /// (within [`SEQUENCE`] bytes) and final byte, but for an ESC straight
    /// before its final byte, which is read as the ESC alone, so a letter
    /// after an ESC stays a name's letter.
    fn sequence(b: &[u8], k: usize) -> usize {
        let Some((intro, opens)) = esc(b, k) else {
            return 0;
        };
        let csi = opens == Opens::Csi;
        let mut at = k + intro;
        let end = (k + SEQUENCE).min(b.len());
        let open = |at: usize, c: u8| -> Option<usize> {
            match b.get(at) {
                Some(&x) if x == c => Some(1),
                Some(b'\\') if b.get(at + 1) == Some(&c) => Some(2),
                _ => None,
            }
        };
        if csi || open(at, b'[').is_some() {
            if !csi {
                at += open(at, b'[').unwrap_or(0);
            }
            // To its real end, however long: its parameters are one class of
            // byte, read once.
            while at < b.len() && (0x20..=0x3f).contains(&b[at]) && !matches!(b[at], b'%' | b'&') {
                at += 1;
            }
            if at < b.len() && (0x40..=0x7e).contains(&b[at]) && b[at] != b'\\' {
                at += 1;
            }
            return at - k;
        }
        if let Some(n) = open(at, b']').or((opens == Opens::Text).then_some(0)) {
            let mut j = at + n;
            let scan_from = j;
            // A range of the text an earlier scan found no end in: it is
            // skipped wherever this scan meets it.
            let (reading, from, clear) = OSC_CLEAR.get();
            let known = reading == READING.get() && from < clear;
            // A terminator written as an escape is short: read each place
            // within a few bytes of it, so a long run of escapes costs no
            // more at each.
            const TERMINATOR: usize = 32;
            // To its real end, however far: what an earlier scan found no end
            // in is skipped, so each place is looked at once per reading.
            while j < b.len() {
                if known && from <= j && j < clear {
                    j = clear;
                    continue;
                }
                let b = &b[..(j + TERMINATOR).min(b.len())];
                let found = if b[j] == 0x07 {
                    Some(1)
                } else if b[j] == 0xc2 && b.get(j + 1) == Some(&0x9c) {
                    // The 8-bit string terminator.
                    Some(2)
                } else if let Some((n, 0x07)) = escape(b, j) {
                    Some(n)
                } else if let Some((n, _)) = esc(b, j)
                    // ESC `\`, the ESC or the backslash written as escapes or not.
                    && let Some(m) = escape(b, j + n)
                        .filter(|&(_, v)| v == 0x5c)
                        .map(|(m, _)| m)
                        .or_else(|| (b.get(j + n) == Some(&b'\\')).then_some(1))
                {
                    Some(n + m)
                } else {
                    None
                };
                if let Some(len) = found {
                    OSC_CLEAR.set((READING.get(), scan_from, j));
                    return j + len - k;
                }
                j += 1;
            }
            OSC_CLEAR.set((READING.get(), scan_from, j.max(scan_from)));
            // No end at all: only its opening is read, so what follows is read
            // as text.
            return at + n - k;
        }
        let from = at;
        // Not a `%` or `&`, which may start an escape instead.
        while at < end && (0x20..=0x2f).contains(&b[at]) && !matches!(b[at], b'%' | b'&') {
            at += 1;
        }
        // With intermediates, its final byte too.
        if at > from && at < end && (0x30..=0x7e).contains(&b[at]) && b[at] != b'\\' {
            at += 1;
        }
        at - k
    }

    /// What is at `k`: a control sequence, a character a viewer doesn't show
    /// or a control (raw, or as an escape), any other escape, or a plain
    /// character. Each with its length.
    enum Item {
        Sequence(usize),
        Unseen(usize),
        Escape(usize, u32),
        Char(usize, char),
    }

    #[cfg(test)]
    thread_local! {
        /// How many places the reading has looked at, for tests that bound it.
        pub(super) static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    fn item(text: &[u8], k: usize) -> Item {
        #[cfg(test)]
        STEPS.with(|s| s.set(s.get() + 1));
        // Most of a line: printable ASCII that starts nothing.
        let c = text[k];
        if (0x20..0x7f).contains(&c) && !matches!(c, b'\\' | b'%' | b'&') {
            return Item::Char(1, char::from(c));
        }
        let n = sequence(text, k);
        if n > 0 {
            return Item::Sequence(n);
        }
        if let Some((n, v)) = escape(text, k) {
            let shown = char::from_u32(v).is_none_or(|c| !unseen(c));
            return match control(v) || !shown {
                true => Item::Unseen(n),
                false => Item::Escape(n, v),
            };
        }
        let w = match text[k] {
            0x00..=0x7f => 1,
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            _ => 4,
        };
        let c = std::str::from_utf8(&text[k..(k + w).min(text.len())])
            .ok()
            .and_then(|s| s.chars().next())
            .unwrap_or('\u{fffd}');
        if unseen(c) || control(u32::from(c)) {
            return Item::Unseen(w);
        }
        Item::Char(w, c)
    }

    /// Each name in `b`, read past what a viewer doesn't show, and the value
    /// after it where the text between holds a separator in any form.
    fn values(b: &[u8], cuts: &mut Vec<(usize, usize)>) {
        let mut name: Vec<u8> = Vec::with_capacity(NAME);
        let mut joined = false;
        let mut started = false;
        // Whether a `{` stands straight before the name.
        let mut braced = false;
        let mut seen = Value::default();
        // Where the last value hidden ends: a value found to start before it
        // ends where that one does, and is hidden already.
        let mut covered = 0;
        // Whether the name as it stands has been tried as ending at a
        // character a viewer doesn't show or a control sequence.
        let mut tried = false;
        // Where in `name` a control stood: it also parts words, so the name
        // after it counts on its own as well.
        let mut bounds: Vec<usize> = Vec::new();
        // How many letters `name` holds: none, and it names nothing.
        let mut letters = 0usize;
        let mut k = 0;
        while k < b.len() {
            let at = match item(b, k) {
                // A backslash and one letter that stands for a control is read
                // as an escape here, for its letter (below).
                Item::Unseen(n) => match escape(b, k) {
                    Some((m, v)) if m == n && letter_escape(b[k + n - 1], v) => Item::Escape(n, v),
                    _ => Item::Unseen(n),
                },
                other => other,
            };
            match at {
                Item::Sequence(n) | Item::Unseen(n) => {
                    // The name may end here, the control setting it apart
                    // from its value, as well as go on past it.
                    if started
                        && !tried
                        && letters > 0
                        && named(&name, &bounds)
                        && let Some((start, _)) = separator_after(b, k, joined, braced)
                        && start >= covered
                    {
                        let (end, _) = seen.read(b, start);
                        cuts.push((start, end));
                        covered = end;
                    }
                    tried = started;
                    joined |= started;
                    // A control parts words; a character a viewer doesn't
                    // show joins them.
                    if (matches!(at, Item::Sequence(_)) || unseen_control(b, k))
                        && bounds.last() != Some(&name.len())
                    {
                        bounds.push(name.len());
                    }
                    k += n;
                    continue;
                }
                Item::Char(1, c) if name_char(c as u8) => {
                    if !started {
                        braced = k > 0 && b[k - 1] == b'{';
                    }
                    // Past the longest name, only its last part is kept, which
                    // holds any name part ending here.
                    if name.len() >= NAME {
                        let cut = name.len() - NAME / 2;
                        letters -= name[..cut]
                            .iter()
                            .filter(|c| c.is_ascii_alphabetic())
                            .count();
                        name.drain(..cut);
                        bounds.retain_mut(|at| match at.checked_sub(cut) {
                            Some(kept) => {
                                *at = kept;
                                true
                            }
                            None => false,
                        });
                    }
                    name.push((c as u8).to_ascii_lowercase());
                    letters += usize::from(c.is_ascii_alphabetic());
                    started = true;
                    tried = false;
                    k += 1;
                    continue;
                }
                _ => {}
            }
            if started
                && letters > 0
                && named(&name, &bounds)
                && let Some((start, plain)) = separator_after(b, k, joined, braced)
                && start >= covered
                && let (end, marked) = seen.read(b, start)
                && (!plain || marked)
            {
                cuts.push((start, end));
                covered = end;
                k = end;
                name.clear();
                letters = 0;
                bounds.clear();
                joined = false;
                started = false;
                continue;
            }
            name.clear();
            letters = 0;
            bounds.clear();
            joined = false;
            started = false;
            k += match at {
                // A backslash and one letter may be an escape or a backslash
                // before a word: the letter starts a name as well.
                Item::Escape(n, v) if letter_escape(b[k + n - 1], v) => {
                    name.push(b[k + n - 1].to_ascii_lowercase());
                    letters = 1;
                    started = true;
                    joined = true;
                    braced = false;
                    n
                }
                Item::Escape(n, _) | Item::Char(n, _) => n,
                Item::Sequence(n) | Item::Unseen(n) => n,
            };
        }
    }

    /// The last value read: where it started and ended, and the last place in
    /// it that something other than a plain character stands. A value that
    /// starts inside it ends where it does, so a line of names and
    /// separators with no space is read once.
    #[derive(Default)]
    struct Value {
        start: usize,
        end: usize,
        mark: Option<usize>,
    }

    impl Value {
        /// The value starting at `start`: its end, and whether anything other
        /// than plain characters stands in it.
        fn read(&mut self, b: &[u8], start: usize) -> (usize, bool) {
            if !(self.start <= start && start < self.end) {
                self.start = start;
                self.mark = None;
                let mut end = start;
                // To the next whitespace, quote or `)`, or a pair's end before
                // nothing or the next pair. An escape inside the value, escaped
                // whitespace included, is part of it, but for an escaped quote,
                // which ends it.
                while end < b.len() {
                    match item(b, end) {
                        Item::Char(_, c) if c.is_whitespace() => break,
                        Item::Char(_, '"' | '\'' | ')') => break,
                        // A pair's end, before nothing or the next pair.
                        Item::Char(_, '&' | ';' | ',') if pair_follows(b, end + 1) => break,
                        Item::Escape(_, 0x22 | 0x27) => break,
                        Item::Char(n, _) => end += n,
                        Item::Escape(n, _) | Item::Sequence(n) | Item::Unseen(n) => {
                            self.mark = Some(end);
                            end += n;
                        }
                    }
                }
                self.end = end;
            }
            (self.end, self.mark.is_some_and(|m| m >= start))
        }
    }

    /// The start of the value after a name that ends at `k`, if the text
    /// between holds a separator in any form, and whether all that stands
    /// there (the name included) is plain: what the strict reading's levels
    /// read. `braced`: a `{` stands straight before the name.
    fn separator_after(b: &[u8], k: usize, joined: bool, braced: bool) -> Option<(usize, bool)> {
        // Whether a `{` is open: a placeholder's `}` then closes it.
        let mut open = braced;
        let mut signal = false;
        // Whether a separator other than a plain `=` or `:` has been seen.
        let mut marked = false;
        // How many plain ones have.
        let mut seps = 0;
        let mut plain = !joined;
        let mut at = k;
        loop {
            if at >= b.len() {
                return None;
            }
            if at - k >= REACH {
                // Fail closed: once a separator is seen, the next run of a
                // name's or a value's characters is the value.
                if !signal {
                    return None;
                }
                // Past what an earlier scan found no value's character in.
                let (reading, from, next) = NEXT_CONTENT.get();
                let known = reading == READING.get() && from < next;
                let scan_from = at;
                let found = loop {
                    if known && from <= at && at < next {
                        at = next;
                        continue;
                    }
                    if at >= b.len() {
                        break None;
                    }
                    match item(b, at) {
                        Item::Char(_, c) if c.is_alphanumeric() => break Some(at),
                        Item::Escape(_, v)
                            if v == BYTE
                                || char::from_u32(v).is_some_and(char::is_alphanumeric) =>
                        {
                            break Some(at);
                        }
                        Item::Sequence(n)
                        | Item::Unseen(n)
                        | Item::Escape(n, _)
                        | Item::Char(n, _) => at += n,
                    }
                };
                NEXT_CONTENT.set((READING.get(), scan_from, at));
                return found.map(|at| (at, false));
            }
            match item(b, at) {
                Item::Sequence(n) => {
                    signal = true;
                    marked = true;
                    plain = false;
                    at += n;
                }
                Item::Unseen(n) => {
                    signal |= unseen_control(b, at);
                    marked |= signal;
                    plain = false;
                    at += n;
                }
                // A letter, a digit or a byte of data, written as an escape,
                // starts the value.
                Item::Escape(_, v)
                    if v == BYTE || char::from_u32(v).is_some_and(char::is_alphanumeric) =>
                {
                    return signal.then_some((at, plain));
                }
                Item::Escape(n, v) => {
                    // Escaped whitespace isn't a separator.
                    signal |= !char::from_u32(v).is_some_and(char::is_whitespace);
                    marked |= signal;
                    plain = false;
                    at += n;
                }
                Item::Char(n, c) => {
                    if c.is_alphanumeric() {
                        return signal.then_some((at, plain));
                    }
                    match c {
                        // What ends a pair, or what a name in code (a call, a
                        // block) goes on with, and a placeholder closed.
                        ';' | ',' | '&' if !signal || pair_follows(b, at + 1) => return None,
                        ';' | ',' | '&' => plain = false,
                        '{' | '(' if !signal => return None,
                        '{' => {
                            open = true;
                            plain = false;
                        }
                        '}' if open
                            && seps == 1
                            && !marked
                            && (closes(b, at + 1)
                                || (matches!(b.get(at + 1), Some(b':' | b'='))
                                    && closes(b, at + 2))) =>
                        {
                            return None;
                        }
                        // One plain separator is what the strict reading's
                        // levels read; another after it is more.
                        '=' | ':' => {
                            plain &= !signal;
                            signal = true;
                            seps += 1;
                        }
                        '"' | '\'' | ' ' | '\t' => {}
                        c if c.is_ascii() && c != '>' => plain = false,
                        c if c.is_whitespace() => plain = false,
                        _ => {
                            signal = true;
                            marked = true;
                            plain = false;
                        }
                    }
                    at += n;
                }
            }
        }
    }

    /// Whether what follows a pair's end at `at` is nothing, or the next
    /// pair's name and separator: the pair before it had no value.
    fn pair_follows(b: &[u8], at: usize) -> bool {
        let at = at
            + b[at.min(b.len())..]
                .iter()
                .take_while(|&&c| c == b' ')
                .count();
        let n = b[at.min(b.len())..]
            .iter()
            .take_while(|&&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
            .count();
        match n {
            // Nothing: the line's end, whitespace or another stop.
            0 => b.get(at).is_none_or(|c| {
                c.is_ascii_whitespace() || matches!(c, b'&' | b';' | b',' | b'"' | b'\'' | b')')
            }),
            _ => matches!(b.get(at + n), Some(b'=' | b':')),
        }
    }

    /// Whether an escape that ends in `last` and stands for `v` is a
    /// backslash and one letter (`\\t`, `\\e`…), however the backslash is
    /// written.
    fn letter_escape(last: u8, v: u32) -> bool {
        let stands = match last {
            b'a' => 0x07,
            b'b' => 0x08,
            b't' => 0x09,
            b'n' => 0x0a,
            b'v' => 0x0b,
            b'f' => 0x0c,
            b'r' => 0x0d,
            b'e' | b'E' => 0x1b,
            _ => return false,
        };
        v == stands
    }

    /// Whether `at` is the line's end or whitespace.
    fn closes(b: &[u8], at: usize) -> bool {
        b.get(at).is_none_or(u8::is_ascii_whitespace)
    }

    /// Whether the character a viewer doesn't show at `at` is a control
    /// (raw or as an escape), which stands as a separator.
    fn unseen_control(b: &[u8], at: usize) -> bool {
        match escape(b, at) {
            Some((_, v)) => control(v),
            None => {
                b[at] < 0x20
                    || b[at] == 0x7f
                    || (b[at] == 0xc2 && matches!(b.get(at + 1), Some(0x80..=0x9f)))
            }
        }
    }

    /// The run before `/announce` or `/scrape` with no scheme before it: a
    /// path segment of a passkey's shape.
    fn tracker_runs(b: &[u8], cuts: &mut Vec<(usize, usize)>) {
        for word in [b"/announce".as_slice(), b"/scrape"] {
            let mut from = 0;
            while let Some(at) = b[from..]
                .windows(word.len())
                .position(|w| w.eq_ignore_ascii_case(word))
                .map(|p| p + from)
            {
                from = at + word.len();
                let start = b[..at]
                    .iter()
                    .rposition(|&c| !(c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')))
                    .map_or(0, |p| p + 1);
                let run = &b[start..at];
                if start > 0
                    && b[start - 1] == b'/'
                    && run.len() >= 16
                    && run.iter().any(u8::is_ascii_digit)
                {
                    cuts.push((start, at));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::strategy::Strategy;

    #[test]
    fn credentials_are_removed_and_the_rest_kept() {
        assert_eq!(
            scrub(
                "https://idx.example/api?t=search&apikey=abc&cat=2000",
                Form::Absolute
            ),
            "https://idx.example/api?t=search&apikey=[redacted]&cat=2000"
        );
        assert_eq!(
            scrub("/api/v1/feeds/x.rss?token=lsf_abc&limit=5", Form::Request),
            "/api/v1/feeds/x.rss?token=[redacted]&limit=5"
        );
        assert_eq!(
            scrub(
                "http://admin:hunter2@192.168.1.5:8080/api/v2",
                Form::Absolute
            ),
            "http://[redacted]@192.168.1.5:8080/api/v2"
        );
        assert_eq!(
            scrub(
                "https://t.example/0f1e2d3c4b5a69788796a5b4c3d2e1f0/announce",
                Form::Absolute
            ),
            "https://t.example/[redacted]/announce"
        );
        assert_eq!(
            scrub(
                "https://t.example/announce?passkey=xyz#frag",
                Form::Absolute
            ),
            "https://t.example/announce?passkey=[redacted]"
        );
        for name in [
            "X-Api-Key",
            "access_token",
            "client_secret",
            "Torrent_Pass",
            "SID",
        ] {
            let s = scrub(&format!("https://h/p?{name}=v1"), Form::Absolute);
            assert_eq!(s, format!("https://h/p?{name}=[redacted]"));
        }
        assert_eq!(
            scrub("magnet:?xt=urn:btih:abc", Form::Absolute),
            "magnet:[redacted]"
        );
        // Words in a path stay.
        assert_eq!(
            scrub("https://h/announcements/latest", Form::Absolute),
            "https://h/announcements/latest"
        );
        // A raw password holding `@` goes whole; one holding `/`, `?` or
        // `#` takes the rest with it, since what follows may not be the host.
        assert_eq!(
            scrub("https://u:pa/ss@host/x", Form::Absolute),
            "https://[redacted]"
        );
        assert_eq!(
            scrub("http://u:p#w@host/", Form::Absolute),
            "http://[redacted]"
        );
        assert_eq!(
            scrub("https://registry.npmjs.org/@scope/pkg", Form::Absolute),
            "https://[redacted]"
        );
        assert_eq!(
            scrub("https://h.example/s?q=a@b", Form::Absolute),
            "https://[redacted]"
        );
        assert_eq!(
            scrub("https://u:p@a@s@host:81/x?y=1", Form::Absolute),
            "https://[redacted]@host:81/x?y=1"
        );
        assert_eq!(
            scrub("https://u:pa/ss@host", Form::Absolute),
            "https://[redacted]"
        );
        // No `@`: the host stays.
        assert_eq!(
            scrub("https://host/a/b", Form::Absolute),
            "https://host/a/b"
        );
    }

    proptest::proptest! {
        /// The value of either name goes, in a link and in free text.
        #[test]
        fn a_code_under_its_name_is_removed(
            name in proptest::sample::select(vec!["pin", "otp"]),
            value in "[g-z]{4,8}",
        ) {
            proptest::prop_assert_eq!(
                scrub(&format!("https://h.example/l?{name}={value}&page=2"), Form::Absolute),
                format!("https://h.example/l?{name}={REDACTED}&page=2")
            );
            proptest::prop_assert_eq!(
                scrub_text(&format!("{name}={value}")),
                format!("{name}={REDACTED}")
            );
        }
    }

    #[test]
    fn free_text_loses_queries_and_hash_like_runs() {
        let hash = "c9e15763f722f23e98a29decdfae341b98d53056";
        let text = format!(
            "error sending request for url (https://u:p@t.example/abcdef0123456789abcdef/announce?passkey=s3cr3t&info_hash=%AB): timed out; got {hash} from \"magnet:?xt=urn:btih:{hash}\""
        );
        let s = scrub_text(&text);
        for secret in ["u:p", "s3cr3t", "abcdef0123456789abcdef", hash, "%AB"] {
            assert!(!s.contains(secret), "{secret} in {s}");
        }
        assert!(s.starts_with("error sending request for url (https://[redacted]@t.example/[redacted]/announce): timed out"), "{s}");
        assert!(s.contains("magnet:[redacted]"), "{s}");
        for (text, secret) in [
            (
                "got key lsk_AbCdEfGh_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG for x",
                "lsk_AbCd",
            ),
            ("token lsf_AbCdEfGh_secret-part ok", "lsf_AbCd"),
            ("Authorization: Bearer abc.def-ghi rejected", "abc.def"),
            ("header X-Api-Key: s3cr3tvalue was wrong", "s3cr3tvalue"),
            ("GET /api/v1/feeds/x.rss?token=t0ken123&limit=5", "t0ken123"),
            ("apikey=k3y passkey: pk", "k3y"),
        ] {
            let s = scrub_text(text);
            assert!(!s.contains(secret), "{secret} in {s}");
        }
        assert!(scrub_text("passkey: pk").ends_with("[redacted]"));
        // Quoted values, space around the separator, any space after Bearer.
        for (text, secret) in [
            (r#"password: "hunter 2" rejected"#, "hunter 2"),
            (r#"api_key: "k3y""#, "k3y"),
            (r#"{"x-api-key": "k3y", "n": 1}"#, "k3y"),
            ("token='t0k' then", "t0k"),
            ("token = t0k then", "t0k"),
            ("password =\th2", "h2"),
            ("Authorization: Bearer\t abc.def", "abc.def"),
            ("Bearer  abc.def", "abc.def"),
            ("Authorization:   Bearer    abc.def", "abc.def"),
            ("credentials: c3d", "c3d"),
            ("aws_credential=c3d", "c3d"),
            ("Authorization: token ghp_s3cr3t rejected", "ghp_s3cr3t"),
            ("authorization: Digest d1g3st", "d1g3st"),
            (r#"password: "a\"b s3cr3t" next"#, "s3cr3t"),
            ("jwt=eyJ0", "eyJ0"),
            ("pw: hunter2", "hunter2"),
            ("cookie: sid=abc123", "abc123"),
            ("set token%3Ds3cr3t%26x", "s3cr3t"),
            ("api_key%3as3cr3t", "s3cr3t"),
        ] {
            let s = scrub_text(text);
            assert!(!s.contains(secret), "{secret} in {s}");
        }
        assert_eq!(
            scrub_text(r#"{"x-api-key": "k3y", "n": 1}"#),
            r#"{"x-api-key": "[redacted]", "n": 1}"#
        );
        assert_eq!(scrub_text("token = t0k then"), "token = [redacted] then");
        assert_eq!(
            scrub_text("Authorization: token ghp_x rejected"),
            "Authorization: [redacted] rejected"
        );
        // A raw userinfo holding `,`, `'` or `)` isn't cut short.
        for (text, secret) in [
            ("err for url (https://u:p,w@host/x)", "p,w"),
            ("proxy socks5://user:pa'ss@h:1080 failed", "pa'ss"),
            ("got https://u:p)w@h/ back", "p)w"),
        ] {
            let s = scrub_text(text);
            assert!(
                !s.contains(secret) && s.contains("[redacted]@h"),
                "{secret} in {s}"
            );
        }
        assert_eq!(
            scrub_text("err for url (https://u:p,w@host/x)"),
            "err for url (https://[redacted]@host/x)"
        );
        // Without userinfo, `url_char` still ends a URL.
        assert_eq!(
            scrub_text("see (https://h.example/x), then"),
            "see (https://h.example/x), then"
        );
        assert_eq!(scrub_text("limit=5 and size: 7"), "limit=5 and size: 7");
        let base32 = "ZHQVOY7XELZD5GFCTXW6X2RUDOMNKMCW";
        assert_eq!(scrub_text(&format!("x {base32} y")), "x [hidden] y");
        // Ordinary text is untouched, a stray "://" included.
        assert_eq!(scrub_text("a :// b 12345"), "a :// b 12345");
        assert_eq!(
            scrub_text("first run: open http://localhost:8191/ and enter setup token ABCD-1234"),
            "first run: open http://localhost:8191/ and enter setup token ABCD-1234"
        );
    }

    #[test]
    fn a_raw_hard_stop_in_a_password_goes_whole() {
        for c in [' ', '"', '<', '>', '`'] {
            let url = format!("https://u:pa{c}ss@host/x");
            let s = scrub_text(&format!("err for {url} then"));
            assert!(!s.contains("ss@") && !s.contains("pa"), "{c:?}: {s}");
            assert!(s.contains("[redacted]@host/x"), "{c:?}: {s}");
            for form in [Form::Absolute, Form::Request] {
                let s = scrub(&url, form);
                assert_eq!(s, "https://[redacted]@host/x", "{c:?} {form:?}");
            }
            // A target that isn't absolute keeps the request rules, its
            // query's credentials included.
            let s = scrub("x?token=S3cr3t&u=http://h", Form::Request);
            assert!(!s.contains("S3cr3t"), "{s}");
            // A request target that holds a URL in its query.
            let s = scrub(&format!("/go?to={url}&n=1"), Form::Request);
            assert!(!s.contains("pa") && s.ends_with("to=[redacted]&n=1"), "{s}");
        }
        // The `@` may sit past several hard stops, within the look-ahead.
        let s = scrub_text("https://u:a b\"c<d>e`f@host/x");
        assert_eq!(s, "https://[redacted]@host/x");
        // A password holding an `@` and a space: the last `@` wins.
        let s = scrub_text("x https://u:a@b c@host/p y");
        assert_eq!(s, "x https://[redacted]@host/p y");
        // Past the look-ahead, or on the next line, an `@` isn't userinfo.
        let far = format!("https://h.example {} me@x", "w".repeat(USERINFO_LOOKAHEAD));
        assert!(scrub_text(&far).starts_with("https://h.example "));
        assert_eq!(
            scrub_text("https://h.example\nme@x"),
            "https://h.example\nme@x"
        );
        // A long raw password holding a URL-ending `)` still goes whole,
        // past the look-ahead (the narrow rule runs to a hard stop).
        let long = format!(
            "x https://u:{}){}@host/x y",
            "p".repeat(600),
            "q".repeat(10)
        );
        assert_eq!(scrub_text(&long), "x https://[redacted]@host/x y");
        // The typed wrappers, as a line renders them.
        for c in [' ', '"', '<', '>', '`'] {
            for (url, form) in [
                (format!("https://u:pa{c}ss@host/x"), Form::Absolute),
                (format!("http://u:pa{c}ss@host/x?apikey=k"), Form::Request),
            ] {
                let v = match form {
                    Form::Absolute => crate::Url::new(&url),
                    Form::Request => crate::Url::request(&url),
                };
                let shown = crate::IntoValue::<crate::kind::Url>::into_value(v)
                    .render(crate::Mask::NONE.with(crate::Kind::Url), false, None)
                    .to_string();
                assert!(
                    !shown.contains("pa") && !shown.contains("=k"),
                    "{c:?}: {shown}"
                );
                assert!(shown.contains("[redacted]@host/x"), "{c:?}: {shown}");
            }
        }
        // A form-encoded URL in a query value, and a network-path reference.
        for encoded in [
            "https%3A%2F%2Fu%3AS3CRET%40h",
            "https%3a%2f%2fu%3aS3CRET%40h",
            "https%3A//u:S3CRET@h",
        ] {
            let s = scrub(&format!("/x?u={encoded}&n=1"), Form::Request);
            assert!(
                !s.contains("S3CRET") && s.ends_with("u=[redacted]&n=1"),
                "{s}"
            );
        }
        assert_eq!(scrub("//u:S3CRET@h/x", Form::Request), "//[redacted]@h/x");
        // An IPv6 literal host doesn't end the URL at its `]`.
        let s = scrub_text("x http://[::1]:6969/ann/0123456789abcdef0123?passkey=K y");
        assert_eq!(s, "x http://[::1]:6969/ann/[redacted] y");
        let s = scrub_text("x https://u:p@[2001:db8::1]/a?passkey=K y");
        assert_eq!(s, "x https://[redacted]@[2001:db8::1]/a y");
        // Over-redaction of an ambiguous line is accepted.
        assert_eq!(
            scrub_text("see https://a.example and me@x.org"),
            "see https://[redacted]@x.org"
        );
        // X-log-url-redact-2: with no sign of userinfo, the wide rule runs
        // over `/` and the hard stops to a line break, since a raw `/` and a
        // hard stop may be in a password (`http://<secret>/"@h/`).
        assert_eq!(
            scrub_text("see https://a.example/p and me@x"),
            "see https://[redacted] [redacted] [redacted]"
        );
        assert_eq!(
            scrub_text("see https://a.example/p\nme@x"),
            "see https://a.example/p\nme@x"
        );
    }

    #[test]
    fn debug_forms_of_url_lose_their_secrets() {
        let passkey = "0123456789abcdef0123";
        let parsed = ::url::Url::parse(&format!(
            "https://us3r:p4ss@h.example/ann/{passkey}?passkey=k3y#fr4g"
        ))
        .unwrap();
        let debug = format!("{parsed:?}");
        assert!(debug.contains("p4ss") && !debug.contains("://"), "{debug}");
        for text in [
            format!("request to {debug} failed"),
            format!("{:#?}", parsed),
            format!("x {:?}", Some(&parsed)),
        ] {
            let s = scrub_text(&text);
            for secret in ["us3r", "p4ss", passkey, "k3y", "fr4g"] {
                assert!(!s.contains(secret), "{secret} in {s}");
            }
            assert!(s.contains("h.example"), "{s}");
        }
        let s = scrub_text(&debug);
        assert!(s.contains(r#"path: "/ann/[redacted]""#), "{s}");
        assert!(s.contains(r#"query: Some("[redacted]")"#), "{s}");
        assert!(s.contains(r#"password: Some("[redacted]")"#), "{s}");
        // A path without a passkey-like run stays.
        let plain = format!("{:?}", ::url::Url::parse("https://h/announce").unwrap());
        assert!(scrub_text(&plain).contains(r#"path: "/announce""#));
    }

    /// Asserts that scrubbing `unit` repeated to `times` x `small` bytes,
    /// once, takes at most 2.5x as long as scrubbing `small` bytes `times`
    /// times over (X-flake-trio). The two do the same work if the scrubber
    /// is linear, so they take about as long (1x here, at most about 2x
    /// under heavy load). Equal work means equal spans, so load on the
    /// machine slows both much alike: timing one short run against one
    /// long one doesn't, as a short run fits between another process's
    /// turns.
    ///
    /// What it catches: with a quadratic term `q` times the linear work at
    /// `small` bytes, the ratio is `(1 + times * q) / (1 + q)`, over 2.5x
    /// once `q > 1.5 / (times - 1.5)`: 0.024 for 64 times, 0.111 for 16.
    ///
    /// Each time is the least of interleaved runs. It passes as soon as
    /// the least times are within the bound (after two runs each, the
    /// first warming up), and fails once it has never got there in `RUNS`
    /// runs, or in three and 10 s, so a quadratic scrubber fails in bounded
    /// time. Load can make one pass early only by slowing the short runs
    /// more than the long one, which equal spans make unlikely; it mostly
    /// delays a linear one. The 10 s only bounds the tries: no time on its
    /// own is ever checked.
    fn assert_linear(unit: &str, small: usize, times: usize) {
        assert_linear_after("", unit, small, times);
    }

    /// [`assert_linear`] with `prefix` before the repeated unit.
    fn assert_linear_after(prefix: &str, unit: &str, small: usize, times: usize) {
        assert_linear_built(
            unit,
            |n| format!("{prefix}{}", unit.repeat(n / unit.len())),
            small,
            times,
        );
    }

    /// As [`assert_linear_after`], for the text `build` makes for a size.
    fn assert_linear_built(
        unit: &str,
        build: impl Fn(usize) -> String,
        small: usize,
        times: usize,
    ) {
        const RUNS: usize = 20;
        let large = small * times;
        let texts = [small, large].map(build);
        let mut best = [std::time::Duration::MAX; 2];
        let mut ratio = f64::INFINITY;
        let started = std::time::Instant::now();
        let mut run = 0;
        while run < RUNS && (run < 3 || started.elapsed() < std::time::Duration::from_secs(10)) {
            run += 1;
            for ((text, best), n) in texts.iter().zip(&mut best).zip([times, 1]) {
                let t = std::time::Instant::now();
                for _ in 0..n {
                    std::hint::black_box(scrub_text(std::hint::black_box(text)));
                }
                *best = (*best).min(t.elapsed());
            }
            ratio = best[1].as_secs_f64() / best[0].as_secs_f64();
            if run >= 2 && ratio <= 2.5 {
                return;
            }
        }
        panic!(
            "{unit:?}: {:?} for {large} bytes once, {:?} for {small} {times} times \
             ({ratio:.2}x, over 2.5x in {run} runs)",
            best[1], best[0]
        );
    }

    #[test]
    fn a_control_sequence_cut_off_at_the_line_s_end_is_read_safely() {
        const ESC: [&str; 6] = ["\u{1b}", "\\x1b", "&#27;", "%1B", "\\u001b", "\\E"];
        for open in ESC {
            for close in ESC {
                for body in ["", "0;t", "8;;"] {
                    let line = format!("x pa{open}]{body}{close}");
                    let _ = scrub_text(&line);
                    let _ = scrub_text(&format!("{line}\\"));
                }
            }
        }
    }

    #[test]
    fn scrub_text_is_linear_after_a_control_sequence() {
        for prefix in ["\u{1b}[0m", "\u{1b}]0;"] {
            for unit in ["\\\\", "\\x5c", "%5C", "&#92;", "\\"] {
                assert_linear_after(prefix, unit, 16 << 10, 32);
            }
        }
    }

    // The cases are in four tests, so they can run side by side: as one they
    // ran for minutes after every other test here (X-ci-windows-lib).
    #[test]
    fn scrub_text_is_linear() {
        // 32 KiB 64 times against 2 MiB once, of each: see
        // `assert_linear`. It fails a quadratic term over 0.024 of the
        // linear work at 32 KiB, at least what the old test (256 KiB
        // against 4 MiB, 64x) failed: over 0.031 at 32 KiB.
        for unit in [
            "a://",
            "magnet:",
            "token=",
            "@",
            "://u:p@",
            "a:// ",
            "x magnet:? ",
            "://@",
            "://@http://u:p@h/",
            "?://u:p q",
            // X-log-url-redact-2: look-aheads that cross `://`, magnets
            // that run on, forms without `://`.
            "://u:x",
            "://u:@x\n",
            "x magnet:?dn=a ",
            "magnet:?xt=a b&tr=c ",
            " //a@",
        ] {
            assert_linear(unit, 32 << 10, 64);
        }
    }

    #[test]
    fn scrub_text_is_linear_over_encoded_and_named_values() {
        // As `scrub_text_is_linear`: 32 KiB 64 times against 2 MiB once.
        for unit in [
            "a%3A%2F%2F",
            "http:/",
            "[::1]]",
            "\\\"",
            "token: \"",
            "Bearer token=",
            "password: Some(\"username: \"",
            "a: 'b: \"",
            "x/Authorization: ",
            "Bearer a:",
            "token=token=",
            "magnet:?xt=a &tr=token: ",
            "pass:%2F%2F",
            // Runner's re-review: an encoded magnet and `dn` in a value.
            "token=magnet%3A&dn=",
            "pass: magnet%3A%26dn%3D",
        ] {
            assert_linear(unit, 32 << 10, 64);
        }
    }

    #[test]
    fn scrub_text_is_linear_over_markers_and_escapes() {
        // Runs of markers, escapes, separators and URLs: 16 KiB 32 times
        // against 512 KiB once.
        for unit in [
            "[redacted]://",
            "[redacted]@a/",
            "[hidden] \n://a@",
            ": = \" ",
            "[redacted]: ://h/",
            "[redacted]://[::1]",
            "?token= ://h/",
            "https://h/p x ",
            "%3D%26sid",
            "Bearer http://[::1]",
            "%252525252525252525252526a",
            "\\\\\\\\\\\\n",
            "Bearer %20%20%20%20%20%20%20%20 + + + +\u{a0}\u{a0}[",
            "Bearer+a+",
            "Bearer+[a+",
            "&#32;",
            "\u{1b}[0m",
            "Bearer \"a",
            "Bearer x[ ",
            "&amp;",
            "Bearer&quot;a",
            "&#00",
            "%26#92;",
            "\u{1b}]0;",
            "\u{1b}(",
            "Bearer &quot;a\"",
            "&#xb",
            "&#x0",
            "Bearer+'a'",
            "Bearer [[",
            "Bearer a]",
            "Bearer (",
            "Bearer \"a ",
            "\\\\\"",
            "&a;",
            "\\U0000001b",
            "\u{201c}",
            "&#;",
            "\\x1b[",
            "&ab;",
        ] {
            assert_linear(unit, 16 << 10, 32);
        }
    }

    #[test]
    fn scrub_text_is_linear_over_composed_units() {
        // Units composed from a keyword, what may follow it, and a letter
        // or none.
        const WORDS: [&str; 2] = ["bearer", "Bearer"];
        const AFTER: [&str; 3] = ["", "\u{1b}[0m", "\\E[0m"];
        for word in WORDS {
            for after in AFTER {
                for end in ["", "q"] {
                    assert_linear(&format!("{word}{after}{end}"), 16 << 10, 32);
                }
            }
        }
        assert_linear(&format!("q{} ", WORDS[0]), 16 << 10, 32);
        // A name, then padding, a frame or a separator in each form.
        for joint in [
            "+:",
            "=>",
            "\"\"v",
            "]=",
            "=:",
            "->",
            "[]=",
            "&shy;",
            "%E2%80%8B",
        ] {
            assert_linear(&format!("k{joint}"), 16 << 10, 32);
        }
        // A credential's name, then a part the fifth level reads before
        // its separator (decoration, an ESC in a few spellings) and a
        // separator in turn; or a separator, then a part it reads before the
        // value.
        let esc = '\u{1b}';
        let escs = [
            esc.to_string(),
            format!("&#{}{};", 0, 27),
            format!("%{}1B", "25".repeat(2)),
        ];
        let decorations = ["\"]".to_string(), "[0] ".to_string(), "+".to_string()];
        let separators = [
            "=",
            "->",
            "--->",
            "- >",
            "\u{2192}",
            "\u{2212}>",
            "-\u{ff1e}",
        ];
        let leads = [
            format!("{}{}", '\u{9b}', "&nbsp;"),
            format!("{esc}[&#32;"),
            "%20".into(),
            "]8;;".into(),
            "---> ".into(),
        ];
        for name in ["k", "token"] {
            for (n, part) in escs.iter().chain(&decorations).enumerate() {
                let sep = separators[n % separators.len()];
                assert_linear(&format!("{name}{part}{sep}"), 16 << 10, 32);
            }
            for sep in [separators[2], separators[4], separators[6]] {
                assert_linear(&format!("{name}{sep}"), 16 << 10, 32);
            }
            for lead in &leads {
                assert_linear(&format!("{name}={lead}"), 16 << 10, 32);
            }
        }
    }

    #[test]
    fn scrub_text_is_linear_with_many_words_before_one_run() {
        // Words, then one run each might be read back over.
        for (word, run) in [
            ("bearer", "-"),
            ("token", "-"),
            ("bearer", " "),
            ("token", "\\"),
        ] {
            let build =
                |n: usize| format!("{}{}>", word.repeat(n / 2 / word.len()), run.repeat(n / 2));
            assert_linear_built(&format!("{word} {run}"), build, 4 << 10, 32);
        }
    }

    #[test]
    fn the_second_strict_level_is_read_only_where_it_can_hide_more() {
        for text in [
            "GET /a?x=1&y=2",
            "a & b",
            "100% done",
            "C:\\x\\y",
            "&a b;",
            "say \"hi\"",
        ] {
            assert!(!wide::needs_strict(text, 2), "{text:?}");
        }
        for text in [
            "a&#32;b",
            "a%26#32;b",
            "a\\x26amp;b",
            "a\u{1b}[0mb",
            "Bearer x",
            "a\\x1b[0m",
            "a&ab;",
            "\"a \": b",
        ] {
            assert!(wide::needs_strict(text, 2), "{text:?}");
        }
    }

    #[test]
    fn a_cut_ends_on_a_character_boundary() {
        for pad in 0..8 {
            let line = format!(
                "Bearer ab[{}\u{1b}]0;x{}\u{7} tail",
                "x".repeat(pad),
                "\u{e9}".repeat(60)
            );
            let s = scrub_text(&line);
            assert!(!s.contains("ab["), "{s:?}");
        }
    }

    #[test]
    fn a_bearer_token_s_bracket_runs_within_its_bound_and_line() {
        // Spaces inside a closed group are part of the token.
        let s = scrub_text("Bearer ab[c d]ef next");
        assert!(!s.contains("ef") && s.contains("next"), "{s:?}");
        // An unclosed group stops at the line break.
        let s = scrub_text("Bearer ab[c d\nnext line");
        assert!(!s.contains("c d") && s.contains("next line"), "{s:?}");
        // And past its bound, what follows shows.
        let far = format!("Bearer ab[{} tail", "x ".repeat(40));
        let s = scrub_text(&far);
        assert!(s.ends_with(" tail"), "{s:?}");
    }

    #[test]
    fn a_stray_scheme_separator_never_hides_a_later_url() {
        // The proptest's shrunk failure (X-log-url-redact): the bare `://`
        // took the real URL's `@` for its own userinfo, and the real URL
        // was never searched.
        let s = scrub_text("://@http://u:a00aa0@host.example/x");
        assert!(!s.contains("a00aa0"), "{s}");
        // X-log-url-redact-2: a `://` with no scheme, or an `@` before the
        // first hard stop, marks userinfo, whose look-ahead then runs over
        // later `://`s to the last `@`: the host goes too.
        assert_eq!(s, "://[redacted]://[redacted]@[redacted]");
        for (text, secret) in [
            ("x://@http://u:S3cr3t@h/x", "S3cr3t"),
            ("://@://@https://u:S3cr3t@h/x", "S3cr3t"),
            ("://@/http://u:S3cr3t@h/x", "S3cr3t"),
            ("a://@b http://u:S3 cr3t@h/x", "cr3t"),
            ("://@http://u:pa ss@h/x", "pa"),
            ("://@?x=http://u:S3cr3t@h/", "S3cr3t"),
            ("://#@http://u:S3cr3t@h/", "S3cr3t"),
            ("://[a]@http://u:S3cr3t@h/", "S3cr3t"),
            ("http://a@h/r/https://u:S3cr3t@h2/x", "S3cr3t"),
            // A password that holds a `://` (review).
            ("http://user:S3cr3t://x@h/", "S3cr3t"),
            ("http://u:S3cr3t://@h/", "S3cr3t"),
            ("ftp://u:S3cr/3t://@h/", "S3cr"),
            ("x http://u:S3cr3t://x@h/ y", "S3cr3t"),
        ] {
            let s = scrub_text(text);
            assert!(!s.contains(secret), "{text} -> {s}");
        }
        // A passkey after a nested scheme, or glued to one (security
        // review).
        for (text, secret) in [
            (
                "https://tracker.example/https://a1b2c3d4e5f6a7b8c9d0/announce",
                "a1b2c3d4",
            ),
            (
                "http://h/https://0123456789abcdef0123/announce",
                "0123456789",
            ),
            (
                "http://u:p@h/https://0123456789abcdef0123.example/",
                "0123456789",
            ),
            (
                "see http://u:p@h/dl/0123456789ab_cdefghttp://x.example/y",
                "0123456789",
            ),
            // A credential's value glued to `://` isn't a scheme.
            ("x passkey=Zq9S3cr3t_://", "S3cr3t"),
            ("x passkey=Zq9S3cr3t://h/", "S3cr3t"),
            ("token=S3cr3t://h/x", "S3cr3t"),
            ("x://a@passkey=Zq9S3cr3t/y", "S3cr3t"),
            ("http://h/dl/passkey=Zq9S3cr3t", "S3cr3t"),
            ("x://a@[Zq0123456789abcdef/y", "0123456789"),
            ("http://h/a&Zq0123456789abcdef&b", "0123456789"),
            ("'://?'@passkey=Zq9S3cr3t://&.", "S3cr3t"),
            // The runner's review: a Debug value never takes a later URL's
            // `://`; userinfo is never re-read as a scheme; an `@` in the
            // path hides the host.
            (r#"username: "x username: "http://u:"S3cr3t@h/x"#, "S3cr3t"),
            (r#"path: "@)socks5://u:"'>S3cr3t"%<@[::1]/a/b"#, "S3cr3t"),
            ("ws://u:?@S3cr3t9://@h:80", "S3cr3t"),
            ("http://u:@S3cr3t/@h/", "S3cr3t"),
            ("http://u:@/S3cr3t?@@h.example/x", "S3cr3t"),
            (r#"username: "x http://u:/S3cr3t"@h.example/x"#, "S3cr3t"),
            (
                r#"fragment: Some("http://u:@/S3cr3t?@h.example/x"#,
                "S3cr3t",
            ),
            ("magnet:%3Ahttp://u:]S3cr3t?@h.example/x", "S3cr3t"),
            ("magnet:://>\"@#http://u:]S3cr3t#@h.example/x", "S3cr3t"),
            // Round 3: a raw `/` and a hard stop in a password that `main`
            // hid only because something before it swallowed the span.
            (r#"] ://http://u:@/S3cr3t"@h.example/x"#, "S3cr3t"),
            (r#"x magnet:http://u:/S3cr3t"@h.example/x"#, "S3cr3t"),
            (r#"fragment: Some("http://u:"S3cr3t/@h.example/x"#, "S3cr3t"),
            ("http://u:@/S3 cr3t@h.example/x", "cr3t"),
        ] {
            let s = scrub_text(text);
            assert!(!s.contains(secret), "{text} -> {s}");
        }
        // Each URL keeps what it would keep alone, but a `://` with an `@`
        // after it marks userinfo that may run over the next `://`
        // (X-log-url-redact-2), so the second URL's host goes too.
        assert_eq!(
            scrub_text("see http://h/a then://@https://u:p@h2/b"),
            "see http://h/a then://[redacted]://[redacted]@[redacted]"
        );
        // With no userinfo before it, all up to the next `://` goes: it
        // may be a password holding one. The next URL's scheme went with it,
        // so the rest of that URL goes too.
        assert_eq!(
            scrub_text("go http://h/r/https://h2/b?token=t"),
            "go http://[redacted]://[redacted]"
        );
        // The userinfo's look-ahead runs over the `://` in the password
        // (X-log-url-redact-2), so the host goes with it.
        assert_eq!(
            scrub_text("http://user:hunter2://x@h/ ok"),
            "http://[redacted]://[redacted]@[redacted]/ ok"
        );
        // A URL in the query or fragment is dropped with it.
        assert_eq!(
            scrub_text("go http://h/r?u=https://u:p@h2/b&n=1 ok"),
            "go http://[redacted] ok"
        );
        assert_eq!(
            scrub_text("go http://h/r?u=https://h2/b&token=t ok"),
            "go http://h/r ok"
        );
    }

    #[test]
    fn an_at_in_a_path_never_keeps_a_url_s_userinfo() {
        // An earlier `@` ends the authority: a URL in the path kept its
        // userinfo.
        for (url, form) in [
            ("http://a@h/r/https://u:S3cr3t@h2/x", Form::Absolute),
            ("://@http://u:S3cr3t@host.example/x", Form::Absolute),
            ("http://a@h/u:S3cr3t@h2/", Form::Absolute),
            ("/r/https://u:S3cr3t@h2/x", Form::Request),
            ("/r/x?a&https://u:S3cr3t@h2/x", Form::Request),
            ("/r/x?https://u:S3cr3t@h2/x", Form::Request),
            ("http://u:@S3cr3t/@h/", Form::Absolute),
            ("http://u:@S3cr3t/@h/", Form::Request),
        ] {
            let s = scrub(url, form);
            assert!(!s.contains("S3cr3t"), "{url} {form:?} -> {s}");
        }
        assert_eq!(
            scrub("http://a@h/r/https://u:p@h2/x?n=1", Form::Absolute),
            "http://[redacted]"
        );
        assert_eq!(scrub("/r/https://u:p@h2/x", Form::Request), "/[redacted]");
        assert_eq!(scrub("/x?a&https://h2/", Form::Request), "/x?a&[redacted]");
        // A path without an `@` is untouched.
        assert_eq!(
            scrub("http://a@h/r/x?n=1", Form::Absolute),
            "http://[redacted]@h/r/x?n=1"
        );
    }

    #[test]
    fn a_magnet_link_is_never_shown_in_part() {
        // B-log1: magnet links are never shown, a raw tracker URL in one
        // included (runner, round 4).
        for text in [
            "magnet:?xt=urn:btih:abc&dn=Some.Movie.2020.1080p&tr=http://t.example/announce",
            "magnet:?xt=urn:btih:abc&tr=udp://t.example:6969/announce",
            "magnet:?xt=urn:btih:abc&tr=udp://a.example:80/announce&tr=http://b.example/ann",
            "magnet:?xt=urn:btih:abc&dn=Some.Movie.2020http://t.example/announce",
            // Round 5: a soft end or an IPv6 `]` doesn't end a magnet.
            "magnet:?xt=urn:btih:abc&tr=udp://t.example:80/announce,_@ftp://[::1]/dl/Zq0123456789abcdef0123.torrent",
            "magnet:?xt=urn:btih:abc&dn=Secret,Name.2020&tr=http://t.example/a",
            "magnet:?xt=urn:btih:abc&dn=Secret'Name&tr=http://t.example/a",
            "magnet:?xt=urn:btih:abc&dn=Secret(Name)2020&tr=http://t.example/a",
            "magnet:?xt=urn:btih:abc&dn=Secret[Name]2020&tr=http://t.example/a",
            "magnet:?xt=urn:btih:abc&dn=Secret}Name&tr=http://t.example/a",
            "magnet:?xt=urn:btih:abc&tr=udp://a.example:80/announce,udp://b.example/a",
            "magnet:?xt=urn:btih:abc&tr=udp://[::1]:6969/announce&dn=Secret.Name",
        ] {
            assert_eq!(scrub_text(text), "magnet:[redacted]", "{text}");
            // X-log-url-redact-2: a magnet whose `dn` comes last may run on
            // past a space, so the rest of the text goes with it.
            let dn_last = text
                .rsplit('&')
                .next()
                .is_some_and(|p| p.starts_with("dn="));
            let after = if dn_last { " [redacted]" } else { " ok" };
            assert_eq!(
                scrub_text(&format!("got {text} ok")),
                format!("got magnet:[redacted]{after}"),
                "{text}"
            );
        }
        // Round 6: a URL, a soft end, then a magnet with a raw `tr=` URL.
        for before in [
            "udp://t.example:80/announce,",
            "udp://t.example:80/announce]",
            "udp://t.example:80/announce(",
            "udp://t.example:80/announce'",
            "https://h:443/a,",
            "https://[::1]/a,",
            "http://u:pa]",
        ] {
            let text = format!(
                "see {before}magnet:?xt=urn:btih:abc&dn=SecretName&tr=udp://trk.example/a ok"
            );
            let s = scrub_text(&text);
            assert!(
                !s.contains("trk.example") && !s.contains("SecretName") && s.ends_with(" ok"),
                "{text} -> {s}"
            );
        }
        // Round 7: a magnet inside a password, or with an `@` in its name.
        for text in [
            "see udp://u:magnet:?dn=X SecretPw@h://y ok",
            "see udp://u:magnet:?dn=X\tSecretPw@h://y ok",
            "see udp://u:magnet:?dn=X\"SecretPw@h://y ok",
            "see http://h,magnet:?dn=Name@Group&tr=udp://trk.example/a ok",
        ] {
            let s = scrub_text(text);
            assert!(
                !s.contains("SecretPw") && !s.contains("trk.example") && !s.contains("Group"),
                "{text:?} -> {s}"
            );
        }
        // An IPv6 host in a URL in a fragment keeps its passkey hidden.
        let s = scrub_text("x http://h/x#https://[::1]:6969/ann/Zq0123456789abcdef0123/announce y");
        assert!(!s.contains("0123456789"), "{s}");
        // A glued URL's userinfo stays inside the magnet.
        let s = scrub_text("magnet:?xt=urn:btih:abc&tr=http://u:pa ss@t.example/a ok");
        assert_eq!(s, "magnet:[redacted] ok");
    }

    #[test]
    fn a_raw_password_with_url_syntax_goes_whole() {
        // X-log-url-redact-2, class 1: each leaks on `main` with the URL
        // standing alone.
        for text in [
            // `://` after the secret, and before it.
            "udp://h/xudp://u:@S3CRET\"://@h/x",
            "udp://u:@S3CRET\"://@h/x",
            "ssh://u:://@S3CRET\"@h/",
            "http://u://S3CRET\n@h/x",
            // A raw line break, with no userinfo `@` before it.
            "ssh://u:\nS3CRET@h",
            "wss://u%3AS3CRET\n@h",
            "ssh://u:\r\nS3CRET@h",
            "ftp:///\nS3CRET@h",
            // A `/` and a hard stop with nothing marking the userinfo.
            "http://S3CRET/\"@h/",
            "http://u%3AS3CRET/\"@h/",
        ] {
            for line in [text.to_string(), format!("got {text} ok")] {
                let s = scrub_text(&line);
                assert!(!s.contains("S3CRET"), "{line:?} -> {s:?}");
            }
        }
        // A `/` and then a space with nothing marking the userinfo (the
        // runner withdrew a narrowing that left this one).
        assert!(!scrub_text("see http://S3CRET/ x@h/ ok").contains("S3CRET"));
        // A `:` with no port, or `%3A`, marks it: the look-ahead crosses
        // the line break. With no sign of userinfo it doesn't. The host
        // after a userinfo hidden past a line break goes too.
        assert_eq!(
            scrub_text("ssh://u:\nS3CRET@h ok"),
            "ssh://[redacted]\n[redacted]@[redacted] ok"
        );
        assert_eq!(
            scrub_text("see https://h.example:8080/x\nme@x"),
            "see https://h.example:8080/x\nme@x"
        );
        // An encoded password with no raw `@`: no host holds a `%`.
        assert_eq!(
            scrub("wss://u%3AS3CRET%40h/x", Form::Absolute),
            "wss://[redacted]"
        );
        // A malformed IPv6 literal is no host.
        assert_eq!(
            scrub("http://[::1]x/a", Form::Absolute),
            "http://[::[redacted]"
        );
        assert_eq!(
            scrub("http://[::1]:80/a", Form::Absolute),
            "http://[::1]:80/a"
        );
    }

    #[test]
    fn a_magnet_runs_on_past_a_space_in_its_name() {
        // X-log-url-redact-2, classes 2 and 5 (B-log1).
        for text in [
            "magnet:?xt=urn:btih:abc&dn=Some S3CRET&tr=udp://t.example/a",
            "magnet:?xt=urn:btih:abc&dn=Some\nS3CRET",
            "magnet:?xt=urn:btih:abc&dn=Some\tS3CRET Name",
            "magnet:?xt=urn:btih:abc&kt=a S3CRET",
            "magnet:?xt=urn:btih:abc&tr=http://t.example/a S3CRET&dn=x",
            "magnet:?xt=urn:btih:abc&dn=x&tr=http://t.example/a S3CRET&tr=udp://t/b",
            r#"msg: "see magnet:?xt=urn:btih:abc&dn=a\"S3CRET\" ok""#,
            r#"Custom("magnet:?xt=urn:btih:abc&tr=udp://t/a\"S3CRET\" b")"#,
        ] {
            for line in [text.to_string(), format!("got {text} ok")] {
                let s = scrub_text(&line);
                assert!(
                    !s.contains("S3CRET") && !s.contains("t.example"),
                    "{line:?} -> {s:?}"
                );
            }
        }
        // A name that comes last takes the rest of the text with it; one
        // followed by another parameter ends at the next hard stop.
        assert_eq!(
            scrub_text("add magnet:?xt=urn:btih:abc&dn=Some Name to queue"),
            "add magnet:[redacted] [redacted] [redacted] [redacted]"
        );
        assert_eq!(
            scrub_text("add magnet:?xt=urn:btih:abc&dn=Name&tr=udp://t/a to queue"),
            "add magnet:[redacted] to queue"
        );
    }

    #[test]
    fn a_magnet_inside_a_url_is_never_shown() {
        // X-log-url-redact-2, class 3: the outer URL's soft end once ended
        // the magnet (B-log1).
        for text in [
            "GET http://lodestar:8080/api/add?uri=magnet:?xt=urn:btih:abc&dn=Some.Movie,S3CRET ok",
            "see http://h/x?m=magnet:?xt=urn:btih:abc&tr=udp://t.example/a,S3CRET ok",
            "see http://h/x#magnet:?xt=urn:btih:abc&dn=A)S3CRET ok",
            "see http://h/magnet:?xt=urn:btih:abc&dn=A]S3CRET ok",
            "see http://[::1]magnet%3A%3Fxt%3Durn%3Abtih%3Aabc%26dn%3DS3CRET ok",
        ] {
            let s = scrub_text(text);
            assert!(
                !s.contains("S3CRET") && !s.contains("t.example"),
                "{text:?} -> {s:?}"
            );
        }
        assert!(
            scrub_text("GET http://lodestar:8080/api/add?uri=magnet:?xt=urn:btih:abc&dn=M,2020")
                .starts_with("GET http://lodestar:8080/api/add")
        );
        // The typed rules: a magnet in a query value takes the rest of the
        // query (its own pairs follow it), and one in the path goes too.
        assert_eq!(
            scrub(
                "http://h/api/add?cat=1&uri=magnet:?xt=urn:btih:abc&dn=Some.Movie&tr=udp://t/a",
                Form::Absolute
            ),
            "http://h/api/add?cat=1&uri=[redacted]"
        );
        assert_eq!(
            scrub(
                "/api/add?uri=magnet%3A%3Fxt%3Durn%3Abtih%3Aabc",
                Form::Request
            ),
            "/api/add?uri=[redacted]"
        );
        assert_eq!(
            scrub(
                "http://h/x/magnet:?xt=urn:btih:abc&dn=S3CRET",
                Form::Absolute
            ),
            "http://h/x/magnet:?[redacted]"
        );
    }

    #[test]
    fn a_percent_encoded_magnet_is_a_magnet() {
        // X-log-url-redact-2, class 4.
        for (text, shown) in [
            // Its `dn` comes last, so the rest goes with it.
            (
                "see magnet%3A%3Fxt%3Durn%3Abtih%3Aabc%26dn%3DS3CRET ok",
                "see magnet%[redacted] [redacted]",
            ),
            (
                "see magnet%3A?xt=urn:btih:abc&dn=S3CRET&tr=x ok",
                "see magnet%[redacted] ok",
            ),
            ("see MAGNET%253A%253Fxt%253DS3CRET ok", "see [redacted] ok"),
        ] {
            assert_eq!(scrub_text(text), shown, "{text}");
        }
        assert_eq!(
            scrub("magnet%3A%3Fxt%3Dabc", Form::Absolute),
            "magnet%[redacted]"
        );
    }

    #[test]
    fn a_malformed_ipv6_host_never_ends_the_url_early() {
        // X-log-url-redact-2, class 6.
        for text in [
            "x http://h/x?u=http://[::1]]:80/ann/Zq0123456789abcdef0123/announce y",
            "x http://[::1]]/ann/Zq0123456789abcdef0123/announce y",
            "x http://[::1]]]:6969/Zq0123456789abcdef0123 y",
        ] {
            let s = scrub_text(text);
            assert!(!s.contains("0123456789"), "{text} -> {s}");
            assert!(s.ends_with(" y"), "{text} -> {s}");
        }
    }

    #[test]
    fn url_forms_without_a_raw_scheme_separator_lose_their_secrets() {
        // X-log-url-redact-2, class 7: none is found on `main`.
        for text in [
            "see //u:S3CRET@h/x ok",
            "see (//u:S3CRET@h/x) ok",
            "see //u:\nS3CRET@h/x ok",
            "see http:/u:S3CRET@h/x ok",
            "see ssh:/u:S3CRET@h/x ok",
            "see http:%2F%2Fu:S3CRET@h/x ok",
            "see http:%2F/u:S3CRET@h/x ok",
            "see http%3A%2F%2Fu%3AS3CRET%40h/x ok",
            "see http%3A//u:S3CRET@h/x ok",
            r#"{"url":"http:\/\/u:S3CRET@h\/x"}"#,
            "see http%253A%252F%252Fu%253AS3CRET%2540h ok",
            "GET /login?next=https%3A%2F%2Fu%3AS3CRET%40h%2Fx HTTP/1.1",
        ] {
            let s = scrub_text(text);
            assert!(!s.contains("S3CRET"), "{text:?} -> {s:?}");
        }
        assert_eq!(
            scrub_text("see http:/u:S3CRET@h/x ok"),
            "see http:/[redacted]@h/x ok"
        );
        assert_eq!(
            scrub_text("see //u:S3CRET@h/x ok"),
            "see //[redacted]@h/x ok"
        );
        // Ordinary text keeps its slashes: a comment, a protocol-relative
        // URL with no `@`, a Windows path, `file:/`.
        for text in [
            "a // comment",
            "load //cdn.example/x.js",
            "open C:/Users/x",
            "open file:/tmp/x",
            "a//b@c",
        ] {
            assert_eq!(scrub_text(text), text);
        }
        // A query value holding one, encoded in any mix.
        for value in [
            "http:%2F%2Fu:S3CRET@h",
            "http:\\/\\/u:S3CRET@h",
            "http%3A/%2Fu:S3CRET@h",
        ] {
            // A short word the wide rules show elsewhere (`u`) stays.
            let s = scrub(&format!("/x?u={value}&n=1"), Form::Request);
            assert!(!s.contains("S3CRET") && s.ends_with("&n=1"), "{value}: {s}");
        }
    }

    #[test]
    fn a_credential_glued_on_with_a_colon_or_an_encoded_equals_goes() {
        // X-log-url-redact-2, class 7: in a query pair with no raw `=`, or
        // before a `://`.
        for (url, form) in [
            ("https://h/x?passkey%3DS3CRET", Form::Absolute),
            ("https://h/x?a=1&token:S3CRET&b=2", Form::Absolute),
            ("https://h/x?a=1&passkey%3dS3CRET", Form::Absolute),
            ("/x?u=a&passkey%3DS3CRET", Form::Request),
            ("token:S3CRET://h/x", Form::Absolute),
            ("passkey%3DS3CRET://h/x", Form::Absolute),
            ("https://h/x?u=passkey%3DS3CRET", Form::Absolute),
        ] {
            let s = scrub(url, form);
            assert!(!s.contains("S3CRET"), "{url} {form:?} -> {s}");
        }
        for text in [
            "Bearer passkey%3DS3CRET://h/x",
            "Bearer token:S3CRET://h/x",
            r#"Bearer %3Apassword: Some("S3CRET")"#,
            // A quoted value is read again: its closing quote opened the
            // next field's (fuzz, against `main`).
            r#"Bearer password: Some("username: "udp:%2F%2Fu:S3CRET]?%3A@10.0.0.1:8080/x"#,
            r#"password: Some("username: "S3CRET"#,
            r#"x: "token: "S3CRET""#,
        ] {
            let s = scrub_text(text);
            assert!(!s.contains("S3CRET"), "{text} -> {s}");
        }
    }

    #[test]
    fn a_credential_s_value_is_never_split_into_a_url() {
        // Security review: the separator pass made a URL inside a value.
        for text in [
            r#"{"token":"https:\/\/hooks.slack.com\/services\/T0\/B0\/S3CRETxyz"}"#,
            "secret=https%3A%2F%2Fhooks.slack.com/services/T0/B0/S3CRETxyz ok",
            "token='https%3A%2F%2Fh.example/hook/S3CRETxyz'",
            "GET /announce?passkey=Zq%3A%2F%2FS3CRETxyz HTTP/1.1",
            "username=bob&password=p%3A%2F%2FS3CRETxyz",
            "token%3A%2F%2FS3CRETxyz",
            "Authorization: Bearer abc:%2F%2FS3CRETxyz",
            "password:%2F%2Fab+S3CRETxyz==",
            "?sig%3A%2F%2FS3CRETxyz",
            "key:%252F%252FS3CRETxyz",
            // X-log-url-redact-3's security review: a name the first pass leaves
            // at a URL's end (`/pass` once its query goes) makes the value
            // after it one, though stage 1 never reads it as one.
            r#"https://h/pass?x": "x%3A%2F%2Fh/S3CRETxyz" http:%2F%2Fa.b/"#,
            r"token:\/\/S3CRETxyz",
            "pass:http:/S3CRETxyz",
            "api_key:http%3A%2F%2FS3CRETxyz",
            "x %3A/%2FAuthorization: S3CRETxyz",
            "//]Basic Authorization: -sid%3A@passS3CRETxyz ",
            "://=[:/%2FS3CRETxyz",
        ] {
            let s = scrub_text(text);
            assert!(!s.contains("S3CRET"), "{text:?} -> {s:?}");
        }
        assert_eq!(
            scrub_text("secret=https%3A%2F%2Fh.example/x ok"),
            "secret=[redacted] ok"
        );
    }

    #[test]
    fn a_name_glued_on_never_escapes_with_its_value() {
        // Fresh review: a `Bearer` token, a value or a span that ends on a
        // credential's name kept that name's value.
        for text in [
            "Bearer pass:token: S3CRET",
            r#"Bearer key:password: "S3CRET hunter""#,
            r#"Bearer token:password:"S3CRET"#,
            "Bearer pass%3Authorization: S3CRET",
            r#"Bearer key%3Atoken%3D"S3CRET"#,
            r#"Bearer user:username:"S3CRET"#,
            "bearer\tkey%3DAuthorization: aS3CRET\"",
            "pass:token: S3CRET",
            r#"user:username:"S3CRET"#,
            "magnet:?xt=a &tr=Authorization: S3CRET",
            "//@Bearer S3CRET",
            "x ://S3CRET&magnet:",
            "://S3CRET=magnet:",
            "see https://h/x/token: S3CRET ok",
            "https://h/Some(Bearer Bearer S3CRET",
        ] {
            for s in [
                scrub_text(text),
                scrub(text, Form::Absolute),
                scrub(text, Form::Request),
            ] {
                assert!(!s.contains("S3CRET"), "{text:?} -> {s:?}");
            }
        }
        // A look-ahead over a line break or a `://` took a credential's name
        // into the userinfo (fuzz, against `main`). Free text only: `scrub`
        // takes a URL, and shows these as `main` does.
        for text in [
            "://\nAuthorization: Some(httpx[@S3CRET",
            "://{,\nAuthorization:  @keyS3CRET",
            "://\nAuthorization: passpassword@S3CRET/",
            "Authorization: &tr=://#://@=://S3CRET",
            "http%40sid)https://h/&Basic @key\n:S3CRET",
            "https://h/Basic =Authorization: @%2F/}S3CRETusername",
            "ahttps://h/{//usernamea@S3CRET",
        ] {
            let s = scrub_text(text);
            assert!(!s.contains("S3CRET"), "{text:?} -> {s:?}");
        }
        assert_eq!(
            scrub_text("see https://h/x/token: S3CRET ok"),
            "see https://h/x/token: [redacted] ok"
        );
        // A magnet glued to an authority hides the whole URL.
        assert_eq!(
            scrub("https://S3CRET,magnet:?xt=a", Form::Absolute),
            "https://[redacted]"
        );
    }

    #[test]
    fn a_debug_field_name_in_a_password_keeps_its_at() {
        // Runner (rc.4 delta): a Debug field's name inside a raw password
        // was read as a field, and the value it took held the userinfo's
        // `@`, so what came before showed as a host.
        for text in [
            r#"s3://u:>`S3CRET,path: "x@h/x"#,
            r#"socks5://u:<S3CRET{ fragment: Some("x")@h/x"#,
            r#"https://u:<]S3CRET{ username: "a""@h/x"#,
            r#"wss://u:"S3CRET,query: Some("[@h.example/x"#,
            r#"udp://u:a path: "b"S3CRET@h/x ok"#,
        ] {
            let s = scrub_text(text);
            assert!(!s.contains("S3CRET"), "{text:?} -> {s:?}");
        }
        let s = scrub_text(r#"Url { username: "a@b.example", password: None }"#);
        assert!(!s.contains("b.example"), "{s}");
    }

    #[test]
    fn the_runner_s_review_cases_keep_no_secret() {
        // Runner's review of #460: each hid on `main` and showed at the head
        // the review read.
        for text in [
            // A value whose quote opened before an encoded magnet's span.
            r#"token: "a magnet%3A%3Fxt=b S3CRET""#,
            r#"token="a b magnet%253Axt S3CRET""#,
            r#"token=" magnet%3A%3F http:/u:S3CRET@h"#,
            r#"xpassword: Some(" magnet%3A%3F udp:%2F%2Fu:S3CRET@h/"#,
            // `main` shows this one; it goes too.
            r#"token: "a magnet:?xt=b S3CRET""#,
            // The last magnet before the next `://`, not the first.
            "https://h.example/#magnet:?dn=A B magnet:?xt=a&dn=x@redis://S3CRET \n@h.example/",
        ] {
            let s = scrub_text(text);
            assert!(!s.contains("S3CRET"), "{text:?} -> {s:?}");
        }
        // A Debug value ending on a credential's name never takes the next
        // field's name with its probe (real `url::Url` output).
        for url in [
            "http://user%3A:S3CRETpw@h.example/",
            "https://h.example/dl/key:#S3CRETfrag",
        ] {
            let parsed = ::url::Url::parse(url).unwrap();
            for text in [format!("{parsed:?}"), format!("{parsed:#?}")] {
                let s = scrub_text(&text);
                assert!(!s.contains("S3CRET"), "{text:?} -> {s:?}");
                assert!(s.contains("h.example"), "{text:?} -> {s:?}");
            }
        }
        // Runner's re-review: a hidden value's credential name keeps its own
        // value hidden, however the Debug rules hid the name.
        for text in [
            r#"Login { username: "bob_key=", password: "S3CRET" }"#,
            r#"Feed { query: Some("apikey="), password: "S3CRET" }"#,
            r#"username: "r" Bearer :password: S3CRET"#,
            r#"path: "magnet: password: "S3CRET"#,
            r#"path: "key=/'password: "S3CRET"#,
            r#"://password: Some("z"/@secret=x&S3CRET"#,
            r#"://path: "key:/"@S3CRET"#,
            r#"://username: ":"@key=?://S3CRET"#,
            r#"path: "key=/
pass:"S3CRET"#,
            r#"path: "pw:pw: pw:"S3CRET"#,
        ] {
            let s = scrub_text(text);
            assert!(!s.contains("S3CRET"), "{text:?} -> {s:?}");
        }
        let parsed = ::url::Url::parse("https://h.example/?token=").unwrap();
        let text = format!(r#"{parsed:?} password: "S3CRET""#);
        let s = scrub_text(&text);
        assert!(!s.contains("S3CRET"), "{text:?} -> {s:?}");
        // A name with a space in it ends at a later parameter's word.
        assert_eq!(
            scrub_text("add magnet:?xt=urn:btih:abc&dn=Some Name&tr=udp://t/a to queue"),
            "add magnet:[redacted] [redacted] [redacted] [redacted]"
        );
    }

    #[test]
    fn a_debug_value_glued_to_a_scheme_keeps_no_secret() {
        // Runner, round 4: the run before a Debug value's `://` is shown
        // only if it's a known scheme.
        for text in [
            r#"query: Some("token=S3cr3t9://h/")"#,
            r#"fragment: Some("S3cr3t9http://h/")"#,
            r#"query: Some("a=1&sig=S3cr3t9://x")"#,
        ] {
            let s = scrub_text(text);
            assert!(!s.contains("S3cr3t"), "{text} -> {s}");
        }
        assert_eq!(
            scrub_text(r#"query: Some("http://u:p@h/")"#),
            r#"query: Some("http://[redacted]@")"#
        );
    }

    #[test]
    fn a_port_that_is_no_number_is_a_password() {
        // Runner, round 4: `u:<secret>` with no `@` found.
        for url in ["http://u:S3cr3t9", "http://u:S3cr3t9/x", "http://u:/x"] {
            assert_eq!(scrub(url, Form::Absolute), "http://[redacted]", "{url}");
        }
        assert_eq!(scrub("http://h:8080/x", Form::Absolute), "http://h:8080/x");
        assert_eq!(
            scrub("http://[::1]:6969/x", Form::Absolute),
            "http://[::1]:6969/x"
        );
    }

    #[test]
    fn a_stray_debug_field_never_keeps_a_later_one() {
        // A stray `path: "` ran over the next field, whose value then
        // stayed.
        for text in [
            r#"path: "a fragment: Some("fr4g")"#,
            r#"path: "a, fragment: Some("fr4g") }"#,
            r#"path: "C:" fragment: Some("fr4g")"#,
            r#"x path: "a query: Some("fr4g") fragment: Some("fr4g")"#,
        ] {
            let s = scrub_text(text);
            assert!(!s.contains("fr4g"), "{text} -> {s}");
        }
        assert_eq!(
            scrub_text(r#"path: "a fragment: Some("fr4g")"#),
            r#"path: "a fragment: Some("[redacted]")"#
        );
        // What a stray field covers never stays (security review).
        for text in [
            r#"path: "/dl/fragment: /ABCDEF0123456789abcdef.torrent""#,
            r#"path: "/ann/query: x/0123456789abcdef0123/announce""#,
            r#"path: "fragment: Some("fragment: Some("0123456789abcdefZ"#,
        ] {
            let s = scrub_text(text);
            assert!(!s.contains("0123456789"), "{text} -> {s}");
        }
        // A plain path still keeps its words.
        let plain = format!("{:?}", ::url::Url::parse("https://h/a/b").unwrap());
        assert!(scrub_text(&plain).contains(r#"path: "/a/b""#));
    }

    /// Once the first pass drops a URL's query, a credential's name at the
    /// end of its path (`/pass`, `/key`) takes the value after the quote
    /// (X-log-url-redact-3's security review; fixed in X-log-url-redact-4).
    /// Each of these showed the secret on `main`.
    #[test]
    fn a_name_left_at_a_url_s_end_keeps_its_value_hidden() {
        for (text, want) in [
            (
                r#"https://h/pass?x": "x%3A%2F%2Fh/S3CRETxyz""#,
                r#"https://h/pass": "[redacted]""#,
            ),
            (
                "https://h/key?a': x%3A%2F%2Fh/S3CRETxyz",
                "https://h/key': [redacted]",
            ),
            (
                "https://h/apikey?a=1'=x%3A%2F%2Fh/S3CRETxyz",
                "https://h/apikey'=[redacted]",
            ),
            // Over-redaction accepted: a path that ends in a name, then `=`.
            (
                "GET https://h/api/key?id=7 = 200 OK",
                "GET https://h/api/key = [redacted] OK",
            ),
        ] {
            assert_eq!(scrub_text(text), want, "{text:?}");
        }
        // Ordinary lines whose path ends in a credential's name are kept.
        for (text, want) in [
            (
                "GET https://api.example/v1/auth?x=1: 401 unauthorized",
                "GET https://api.example/v1/auth 401 unauthorized",
            ),
            (
                "POST https://h/session?id=1 status=200 took=12ms",
                "POST https://h/session status=200 took=12ms",
            ),
            (
                "fetch https://h/oauth/token?grant=x failed: connection reset",
                "fetch https://h/oauth/token failed: connection reset",
            ),
            (
                "tracker http://t.example/announce: timeout after 30 s",
                "tracker http://t.example/announce: timeout after 30 s",
            ),
        ] {
            assert_eq!(scrub_text(text), want, "{text:?}");
        }
    }

    #[test]
    #[should_panic(expected = "AnyOf takes 1 to 3 needles")]
    fn any_of_refuses_no_needles() {
        let _ = wide::AnyOf::new(&[]);
    }

    /// The fullwidth `：` and `＝` and a no-break space after `Bearer` still
    /// mark a credential (X-log-url-redact-4, runner's review). Each showed
    /// the secret on `main`.
    #[test]
    fn a_look_alike_separator_still_marks_a_credential() {
        for text in [
            "password：S3CRETxyz ok",
            "token＝S3CRETxyz ok",
            "x-api-key ： S3CRETxyz",
            "X-Token：Bearer\u{a0}S3CRETxyz",
            "see Bearer\u{a0}S3CRETxyz ok",
            "Bearer\u{a0}S3CRETxyz",
            r#"{"password"："S3CRETxyz"}"#,
        ] {
            assert!(!plain_line(text), "{text:?}");
            let s = scrub_text(text);
            assert!(!s.contains("S3CRET"), "{text:?}: {s}");
        }
        // Text around them is kept.
        assert_eq!(scrub_text("時刻：12 ok"), "時刻：12 ok");
    }

    /// A look-alike space right after a separator, or one next to a
    /// look-alike separator, and the other look-alikes, still leave a
    /// credential's value hidden (X-log-url-redact-5, runner's review of
    /// #488). Each showed the secret on `main`, apart from the two guards at
    /// the end, which `main` hides too.
    #[test]
    fn a_look_alike_space_or_separator_keeps_its_value_hidden() {
        for text in [
            "{\"password\":\u{a0}\"S3CRETxyz\"}",
            "token=\u{a0}'S3CRETxyz'",
            "password:\u{a0} S3CRETxyz",
            "x-api-key :\u{3000} S3CRETxyz",
            "Authorization: Bearer\u{a0} S3CRETxyz",
            "password：\u{3000}\"S3CRETxyz\"",
            "password\u{3000}：S3CRETxyz",
            "password\u{fe55}S3CRETxyz",
            "password\u{2236}S3CRETxyz",
            "token\u{fe66}S3CRETxyz",
            "Bearer\u{202f}S3CRETxyz",
            "Bearer\u{2007}S3CRETxyz",
            "Bearer\u{200b}S3CRETxyz",
            "Bearer\u{feff}S3CRETxyz",
            "password\u{200b}:S3CRETxyz",
            // One per table arm the shapes above leave out.
            "password\u{fe13}S3CRETxyz",
            "password\u{a789}S3CRETxyz",
            "password\u{fe30}S3CRETxyz",
            "password\u{0589}S3CRETxyz",
            "password\u{05c3}S3CRETxyz",
            "token\u{a78a}S3CRETxyz",
            "Bearer\u{2002}S3CRETxyz",
            "Bearer\u{3000}S3CRETxyz",
            "Bearer\u{2060}S3CRETxyz",
            "Bearer\u{1680}S3CRETxyz",
            "Bearer\u{0085}S3CRETxyz",
            "Bearer\u{b}S3CRETxyz",
            "password\u{b}:S3CRETxyz",
            // The wide output's own reading (`wide_needs`): the URL's query
            // goes, which leaves `pass` before a look-alike and the value.
            "https://h/pass?x\":\u{3000}\"S3CRETxyz\"",
            "https://h/pass?x\"\u{fe55}\"S3CRETxyz\"",
            "https://h/pass?x\":\u{b}\"S3CRETxyz\"",
            // Why X-log-url-redact-4's reading keeps its three: read with
            // every look-alike, the zero-width space or the ideographic space
            // ends the value early, and only that reading hides it whole.
            "token＝r\u{200b}S3CRETxyz",
            "password＝a\u{3000}S3CRETxyz",
        ] {
            assert!(!plain_line(text), "{text:?}");
            let s = scrub_text(text);
            assert!(!s.contains("S3CRET"), "{text:?}: {s}");
        }
        // Text around them is kept.
        for text in [
            "共 12\u{3000}个",
            "a\u{a0}b ok",
            "時刻：12 ok",
            "ratio 1∶2 ok",
            "IPA /kæːt/ ok",
        ] {
            assert_eq!(scrub_text(text), text);
        }
    }

    /// A `//` URL whose password follows a space, at the start of a
    /// credential's value: the value ends at that space, and only the URL
    /// rules hide the rest (X-log-url-redact-5; `planted_secrets_never_get
    /// _through`'s seed from #489's CI). The unquoted values after `PW: `,
    /// `token=` and `x-api-key: ` showed the secret on `main`. Glued `PW:`
    /// (a raw `://`) and a quoted value are guards: `main` hides them too.
    #[test]
    fn a_network_path_in_a_credential_s_value_keeps_its_password() {
        for before in ["PW:", "PW: ", "token=", "x-api-key: ", "password:\""] {
            for syntax in [" ", "  ", "\t"] {
                let text = format!("{before}//u:{syntax}ZqAA0aaA9@host.example/x");
                assert!(!plain_line(&text), "{text:?}");
                let s = scrub_text(&text);
                assert!(!s.contains("ZqAA0aaA9"), "{text:?}: {s}");
            }
        }
    }

    /// The fast path (X-log-url-redact-3) gives exactly what the slow path
    /// (`scrub_text_slow`: both stages and every `only_more`) gives, on
    /// 2,000,000 soups of 2 to 31 tokens. The tokens are near misses of
    /// every wide rule's trigger (names with no separator, `Some(`,
    /// `magnet`, `bear`, `lsk`, hash-like runs, the markers), so a soup's
    /// length is even across the range. A soup with a trigger planted in it
    /// must be refused.
    #[test]
    fn the_fast_path_matches_both_stages() {
        const TOKENS: &[&str] = &[
            "->",
            "-",
            ">",
            "\u{2192}",
            "\u{2212}",
            "\u{ff0d}",
            "\u{1b}=",
            "-\u{1b}[0m>",
            "-\u{200b}>",
            "\u{61c}",
            "&shy;",
            "\u{9b}",
            "\u{a0}",
            "\u{200c}",
            "ls",
            "sk_",
            "=>",
            "\u{200b}",
            "\u{ad}",
            "\u{300c}",
            "+",
            "\"\"",
            "\u{1b}[0m",
            "\u{1b}]0;t\u{7}",
            "\u{9b}1m",
            "&#32;",
            "&a;",
            "&#x3a",
            "\u{201c}",
            "`",
            "\\t",
            "\\x1b[0m",
            "bea",
            "rer",
            "a",
            "x",
            "ok",
            "h",
            "0",
            "42",
            "_",
            "-",
            ".",
            ",",
            ";",
            "'",
            "?",
            "&",
            "#",
            "(",
            ")",
            "[",
            "]",
            "{",
            "}",
            "<",
            ">",
            "\\",
            "\\'",
            "+",
            "~",
            "*",
            "!",
            "$",
            "|",
            "`",
            " ",
            " ",
            "\n",
            "\t",
            "\r",
            "é",
            "日本",
            "🦀",
            "Some(",
            "Some('",
            "token",
            "password",
            "passkey",
            "apikey",
            "Authorization",
            "Basic ",
            "bear",
            "Bear",
            "bearer",
            "BEARER ",
            "Bearer ",
            "lsk",
            "lsk_",
            "lsf_",
            "ls_",
            "LSK_",
            "magnet",
            "magnet?xt",
            "dn",
            "kt",
            "xt",
            "tr",
            "urn",
            "btih",
            "http",
            "https",
            "www",
            "Url { scheme ",
            "username ",
            "path ",
            "query Some(",
            "[hidden]",
            "[redacted]",
            "0123456789abcdef0123456789abcdef",
            "0123456789ABCDEF0123456789abcdef01234567",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567",
            "MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U",
            // Look-alike spaces take the fast path (X-log-url-redact-5): with
            // no trigger near, the slow path's readings find nothing either.
            "\u{a0}",
            "\u{3000}",
            "\u{2007}",
            "\u{200b}",
            "\u{feff}",
            "\u{b}",
            "下载完成",
        ];
        const TRIGGERS: &[&str] = &[
            ":", "/", "@", "%", "=", "\"", "Bearer", "bEaReR", "lsk_", "lsf_", "LSF_", "：", "＝",
            "\u{fe55}", "\u{2236}", "\u{fe66}", "\u{a78a}",
        ];
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        let soup = |next: &mut dyn FnMut(usize) -> usize| -> Vec<&str> {
            let n = 2 + next(30);
            (0..n).map(|_| TOKENS[next(TOKENS.len())]).collect()
        };
        for _ in 0..2_000_000 {
            let line = soup(&mut next).concat();
            // Some soups spell a trigger across tokens (`bear` `er`): those
            // must be refused, and are checked with the planted ones below.
            if !plain_line(&line) {
                continue;
            }
            assert_eq!(scrub_text_before(&line), scrub_text_slow(&line), "{line:?}");
        }
        // A soup with any trigger planted in it is refused.
        for _ in 0..200_000 {
            let mut tokens = soup(&mut next);
            let at = next(tokens.len() + 1);
            tokens.insert(at, TRIGGERS[next(TRIGGERS.len())]);
            let line = tokens.concat();
            assert!(!plain_line(&line), "{line:?}");
        }
        // Each trigger is refused on its own; near misses are accepted.
        for line in [
            "a:b",
            "a/b",
            "a@b",
            "a%b",
            "a=b",
            "a\"b",
            "Bearer x",
            "xBEARER",
            "lsk_1",
            "Lsf_",
            "a：b",
            "a＝b",
            "a\u{fe55}b",
        ] {
            assert!(!plain_line(line), "{line:?}");
        }
        for line in [
            "",
            "bear er",
            "ls k_",
            "lsk",
            "token x",
            "magnet?xt",
            "日本 🦀",
            // Non-ASCII characters that are no look-alike still take the fast
            // path: `©`, `（`, `ｘ`, `；`, the zero-width non-joiner and `ː`.
            "© （ｘ）；",
            "a\u{200c}b",
            "naːm",
            "a\u{a0}b",
            "共 12\u{3000}个",
            "x\u{200b}y\u{b}z",
        ] {
            assert!(plain_line(line), "{line:?}");
        }
    }

    #[test]
    fn scrub_text_on_a_mebibyte_of_stray_separators_stays_linear() {
        for unit in [
            "://@",
            "://@http://u:p@h/",
            "a://@?",
            "://u:x",
            "magnet:?xt=a b&tr=c ",
            " //a@",
            "token=magnet%3A&dn=",
            "pass: magnet%3A%26dn%3D",
        ] {
            // A mebibyte once against 64 KiB 16 times: stray separators
            // stay linear at the larger size too, failing a quadratic term
            // over 0.111 of the linear work at 64 KiB. The ratio only, as
            // `assert_linear` explains, never a time on its own
            // (X-flake-trio).
            assert_linear(unit, 64 << 10, 16);
        }
    }

    /// A run hidden up to the next `://` takes a percent-encoded magnet in
    /// it whole, its tracker URL with it, instead of leaving
    /// `://<tracker host>` behind (`magnets_keep_no_secret`'s minimal
    /// case, X-log-url-scrub-prop).
    #[test]
    fn a_hidden_run_takes_an_encoded_magnet_whole() {
        for encoded in ["magnet%3A%3F", "MAGNET%3a%3f", "magnet%253A%253F"] {
            for tail in [
                "&tr=udp://trk.invalid/a ok",
                "&tr=http://u:p@trk.invalid/a ok",
            ] {
                for before in ["://", "x://", "\t://", "://token=", "://key%3D"] {
                    let text =
                        format!("{before}{encoded}xt%3Durn%3Abtih%3Aabc%26dn%3DZqA0AaA09{tail}");
                    let s = scrub_text(&text);
                    for kept in ["ZqA0AaA09", "u:p", "invalid"] {
                        assert!(!s.contains(kept), "{text:?} -> {s:?} shows {kept}");
                    }
                    assert!(s.ends_with(" ok"), "{text:?} -> {s:?}");
                }
            }
        }
        // A hard stop between the magnet and the next `://`: the run ends at
        // that `://`, and the magnet's own span still hides the secret.
        let s =
            scrub_text("://magnet%3A%3Fxt%3Durn%3Abtih%3Aabc%26dn%3DZqA0AaA09 x&tr=udp://h/a ok");
        assert!(!s.contains("ZqA0AaA09"), "{s:?}");
        // A URL whose scheme a hidden run took goes whole, its host too.
        assert_eq!(
            scrub_text("a://b&tr=udp://trk.invalid/a ok"),
            "a://[redacted]://[redacted] ok"
        );
    }

    /// A raw magnet whose display name runs on, then a percent-encoded one,
    /// in a run hidden up to the next `://`: the raw one keeps priority, so
    /// its display name carries the span past a raw space and a secret
    /// after it never shows, whatever stands before the run
    /// (X-log-url-scrub-prop).
    #[test]
    fn a_raw_magnet_keeps_priority_in_a_hidden_run() {
        let secret = "ZqMixedSecret9";
        let raws = ["magnet:&dn=", "magnet:?dn=A", "MAGNET:?xt=a&dn="];
        let encoded = [
            "magnet%3A",
            "magnet%253A%253F",
            "magnet%3A%3Fdn%3D",
            "magnet%3A%3Fxt%3Durn%3Abtih%3Aabc%26dn%3D",
            "magnet%3A?dn=",
        ];
        let befores = [
            "://",
            "x://",
            "://token=",
            "://key%3D",
            "http://h/",
            "a ",
            "://u:",
            "://#",
        ];
        for before in befores {
            for raw in raws {
                for enc in encoded {
                    let text = format!("{before}{raw}{enc}:// {secret} more");
                    let s = scrub_text(&text);
                    assert!(!s.contains(secret), "{text:?} -> {s:?}");
                }
            }
        }
    }

    /// Words in `s` holding `Zq`: the tests' synthetic secrets, hosts and
    /// paths, glued to what comes before them or not.
    fn zq_words(s: &str) -> std::collections::BTreeSet<&str> {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.contains("Zq"))
            .collect()
    }

    /// A URL whose start is hidden goes whole: its host, path and userinfo
    /// with it, wherever it ends.
    #[test]
    fn a_url_whose_start_is_hidden_goes_whole() {
        for (text, kept) in [
            // An IPv6 host: its `]` doesn't end the URL.
            ("[redacted]://[::1]:80/ZqPATH9 ok", " ok"),
            ("[redacted]://u:p@[::1]/ZqPATH9 ok", " ok"),
            ("[redacted]://[redacted]]:80/ZqPATH9 ok", " ok"),
            ("[redacted]://a://[::1]/ZqPATH9 ok", " ok"),
            // A percent-encoded `@` in the userinfo, then the real one.
            ("[redacted]://u%40ZqUSER9:p@ZqHOST9/x ok", " ok"),
            // At the end of the input.
            ("[redacted]://ZqHOST9", ""),
            ("x [hidden]://ZqHOST9/ZqPATH9", ""),
            // Whitespace and a credential's separators between, line
            // breaks and other Unicode spaces too.
            ("[redacted]\n://ZqHOST9/p ok", " ok"),
            ("[redacted]\r\n://ZqHOST9/p ok", " ok"),
            ("[redacted]\u{2028}://ZqHOST9/p ok", " ok"),
            ("[redacted]: \"://ZqHOST9/p\" ok", "\" ok"),
            ("[redacted]\t= '://ZqHOST9/p ok", " ok"),
            // Userinfo hidden with no scheme shown before it.
            ("[redacted]@ZqHOST9/ZqPATH9 ok", " ok"),
        ] {
            let s = hide_hidden_schemes(text);
            assert!(zq_words(&s).is_empty(), "{text:?} -> {s:?}");
            assert!(s.ends_with(kept), "{text:?} -> {s:?}");
        }
        // A scheme that shows keeps its URL as before, and a URL's own
        // hidden userinfo keeps its host.
        for text in [
            "see https://ZqHOST9/p ok",
            "https://[redacted]@ZqHOST9/p",
            "http:/[redacted]@ZqHOST9/p",
            "[redacted]https://ZqHOST9/p",
            "[redacted] x://ZqHOST9/p",
        ] {
            assert_eq!(hide_hidden_schemes(text), text);
        }
        // Already hidden whole: left as it is.
        let text = "://[redacted]://[redacted]@[redacted]";
        assert_eq!(hide_hidden_schemes(text), text);
    }

    /// Malformed and cut-off escapes are text: no panic.
    #[test]
    fn malformed_escapes_are_text() {
        for text in [
            "%",
            "x%",
            "%3",
            "%3ab: v",
            "%G1xy: v",
            "%%3Dab",
            "%3%3D",
            "ab%",
            "\\",
            "\\u00",
            "\\x",
            "\\x4",
            "\\0",
            "\\09ab",
            "%5C",
            "%5Cu00",
            "%u",
            "%252",
            "%2525",
            "%25252525",
        ] {
            let _ = scrub_text(text);
            let _ = scrub(text, Form::Absolute);
        }
    }

    /// A credential's value after a URL shows no more than it does alone.
    #[test]
    fn a_value_after_a_query_shows_no_more_than_alone() {
        for host in ["h", "h.example"] {
            for path in ["", "/x"] {
                for query in ["?", "?a=1&", "#"] {
                    for name in CREDENTIAL_NAMES {
                        for sep in [": ", "=", ":\n", "=\r\n", "=\"", "\n"] {
                            for value in ["://ZqHost9/ZqPath9", "://u:ZqPw9@ZqHost9/ZqPath9"] {
                                let tail = format!("{name}{sep}{value} ok");
                                let line = format!("https://{host}{path}{query}{tail}");
                                let s = scrub_text(&line);
                                let alone = scrub_text(&tail);
                                assert!(
                                    zq_words(&s).is_subset(&zq_words(&alone)),
                                    "{line:?} -> {s:?} (alone {alone:?})"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// Junk before a URL, weighted towards the characters URL syntax
    /// turns on.
    fn junk() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::prelude::*;
        let syntax = proptest::sample::select(vec![':', '/', '@', '?', '#', '[', ']']);
        proptest::collection::vec(
            prop_oneof![3 => syntax, 1 => proptest::char::range(' ', '~')],
            0..40,
        )
        .prop_map(|chars| chars.into_iter().collect())
    }

    /// The body of an OSC that sets a link: a generic URL.
    const URL_OSC: &str = "8;;https?://[a-z]{1,8}(\\.[a-z]{2,5})?/[a-z]{0,6}";

    /// An OSC with the given body, escaped: with its ESC's backslashes
    /// repeated (JSON escapes nested one to four deep) and its terminator's
    /// `\` as deep (twice as many, or two to that many); or with its ESC as a
    /// reference, zero-padded or nested, or a percent escape, nested.
    fn escaped_osc(body: &'static str) -> proptest::strategy::BoxedStrategy<String> {
        let json = (
            proptest::sample::select(vec![1usize, 2, 3, 4, 5, 8]),
            0usize..4,
            body,
        )
            .prop_map(|(depth, form, body)| {
                let e = "\\".repeat(depth);
                // As many as the ESC only when nested: one alone is a raw ST.
                let st = match form {
                    0 if depth > 1 => depth,
                    1 if depth > 1 => depth + depth % 2,
                    2 if depth <= 4 => 1 << depth,
                    _ => 2 * depth,
                };
                format!("{e}u001b]{body}{e}u001b{}", "\\".repeat(st))
            });
        let reference = (
            proptest::sample::select(vec!["27", "x1b", "X1B"]),
            0usize..28,
            0usize..8,
            body,
        )
            .prop_map(|(code, zeros, nest, body)| {
                // Zeros after the `x`, if it has one.
                let (x, digits) = code.split_at(usize::from(code.starts_with(['x', 'X'])));
                let (nest, zeros) = ("amp;".repeat(nest), "0".repeat(zeros));
                format!("&{nest}#{x}{zeros}{digits};]{body}%1B%5C")
            });
        let percent = (0usize..14, body)
            .prop_map(|(nest, body)| format!("%{}1B]{body}\\x07", "25".repeat(nest)));
        proptest::prop_oneof![json, reference, percent].boxed()
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(1024))]

        /// A credential's value shows no more in a longer line than it does
        /// alone, whatever URL or magnet text stands before its name and
        /// whatever separates the two.
        #[test]
        fn a_credential_s_value_shows_no_more_in_any_context(
            before in proptest::collection::vec(proptest::sample::select(vec![
                "x/", " ", "://", "a://", "h/", "/", "magnet:", "magnet%3A", "&", "=", ":",
                "\"", "%3F", "%26", "%3D", "%2F", "%20", "?", "#", "dn=", "tr=", "1&", "\n",
            ]), 0..8),
            name in proptest::sample::select(
                [CREDENTIAL_NAMES, CREDENTIAL_PARTS, &["key", "word"]].concat(),
            ),
            sep in proptest::sample::select(vec![
                ": ", ":", "=", "=\"", " ", "\n", "\r\n", "\t", "\u{a0}", "\u{2028}", "\u{3000}", "%0A",
            ]),
            scheme in proptest::sample::select(vec!["https", "udp", "http", ""]),
            userinfo in proptest::sample::select(vec!["", "u:ZqPw9@"]),
            host in proptest::sample::select(vec!["ZqHost9.example", "[::1]"]),
            tail in proptest::sample::select(vec!["", " ok", "\" ok", "&x=1 ok"]),
        ) {
            let value = format!("{scheme}://{userinfo}{host}/ZqPath9{tail}");
            let line = format!("{}{name}{sep}{value}", before.concat());
            let s = scrub_text(&line);
            let alone = scrub_text(&format!("{name}{sep}{value}"));
            proptest::prop_assert!(
                zq_words(&s).is_subset(&zq_words(&alone)),
                "{:?} -> {:?} (alone {:?})", line, s, alone
            );
        }

        /// A `Bearer` token runs on past an IPv6 host, whatever stands before
        /// it and whatever space follows the word.
        #[test]
        fn a_bearer_token_runs_past_an_ipv6_host(
            before in proptest::collection::vec(proptest::sample::select(vec![
                "x ", "a/", "h/", "://", "?", "&", "=", " ",
            ]), 0..4),
            space in proptest::collection::vec(proptest::sample::select(vec![
                " ", "\t", "\u{a0}", "\u{2028}", "\u{3000}", "\u{2003}", "%20", "%C2%A0", "+", "%2B", "%0B",
            ]), 1..4),
            lead in proptest::sample::select(vec!["http://", "https:/", "//", "x/", "", "http:%2F%2F"]),
            host in proptest::sample::select(vec!["[::1]", "[fe80::1%25eth0]", "[fe80::1%eth0]", "[fe80::1%25en-0_x~]"]),
        ) {
            let line = format!("{}Bearer{}{lead}{host}:80/ZqPath9 ok", before.concat(), space.concat());
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }

        /// A `Bearer` token shows nothing, whatever references, control
        /// sequences or quotes stand around it.
        #[test]
        fn a_bearer_token_shows_through_no_decoration(
            seps in proptest::collection::vec(proptest::sample::select(vec![
                " ", "&#32;", "&#x20;", "&#160;", "&#32", "&nbsp;", "&Tab;", "&emsp;", "&ZeroWidthSpace;",
                "&NoBreak;", "&amp;#32;", "\u{1b}[0m", "\u{1b}[1;31m", "%20",
                "\\u{1b}[0m", "\\u001b[1m", "\\x1b[0m", "\\033[0m", "\\e[0m", "&#27;[0m", "&#x1b;[0m",
                "&Zz;", "&q1;", "&#00000000032;", "&#x1F600;",
            ]), 1..4),
            quote in proptest::sample::select(vec!["", "\"", "'", "&quot;", "&#34;"]),
            token in proptest::sample::select(vec!["ZqTok9", "a.ZqTok9-x", "http://[ ::1 ]/ZqP9", "//[::1 ]:80/ZqP9"]),
            tail in proptest::sample::select(vec!["", "ZqTail9", ".ZqTail9"]),
        ) {
            let line = format!("x Bearer{}{quote}{token}{quote}{tail} ok", seps.concat());
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }

        /// A `Bearer` token's brackets, nested or with stray `]`, don't end
        /// it before what follows them.
        #[test]
        fn a_bearer_token_runs_past_its_brackets(
            first in proptest::sample::select(vec!["[", "a"]),
            parts in proptest::collection::vec(proptest::sample::select(vec![
                "[", "]", "::1", "a", ":", ".",
            ]), 0..10),
            lead in proptest::sample::select(vec!["", "//", "a"]),
            sep in proptest::sample::select(vec![" ", "%20", "+"]),
        ) {
            let group = format!("{first}{}", parts.concat());
            let line = format!("x Bearer{sep}{lead}{group}/ZqPath9 ok");
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }

        /// `Bearer` tokens glued one after another, each quoted, all hide.
        #[test]
        fn glued_quoted_bearer_tokens_all_hide(
            tokens in proptest::collection::vec((
                proptest::sample::select(vec!["+", " ", "%20"]),
                proptest::sample::select(vec!["'", "\""]),
            ), 2..4),
        ) {
            let line: String = tokens
                .iter()
                .enumerate()
                .map(|(n, (sep, q))| format!("Bearer{sep}{q}Zq{n}x{q}"))
                .collect();
            let s = scrub_text(&format!("{line} ok"));
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }

        /// A quoted credential's name with space or a control sequence before
        /// its closing quote hides its value as it would without.
        #[test]
        fn a_quoted_name_s_padding_hides_its_value(
            name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            pad in proptest::sample::select(vec![" ", "  ", "\t", "\u{1b}[0m", "\\x1b[0m", " \u{1b}[1m"]),
            q in proptest::sample::select(vec!["\"", "'"]),
            sep in proptest::sample::select(vec![": ", "=", " : "]),
        ) {
            let line = format!("{q}{name}{pad}{q}{sep}{q}ZqSecret9{q} ok");
            let s = scrub_text(&line);
            let alone = scrub_text(&format!("{q}{name}{q}{sep}{q}ZqSecret9{q} ok"));
            proptest::prop_assert!(
                zq_words(&s).is_subset(&zq_words(&alone)),
                "{:?} -> {:?} (alone {:?})", line, s, alone
            );
        }

        /// A credential's name between control sequences is read as the name,
        /// its value hidden as it would be alone.
        #[test]
        fn a_name_between_control_sequences_hides_its_value(
            before in proptest::sample::select(vec![
                "", "x ", "\u{1b}[0m", "\u{1b}[1;31m", "\u{1b}[38;5;208m", "\u{1b}]0;t\u{7}", "\u{1b}(B",
                "\\x1b[0m", "\\033[1m", "&#27;[0m",
            ]),
            after in proptest::sample::select(vec![
                "", "\u{1b}[0m", "\u{1b}[22m", "\u{1b}[39;49m", "\u{1b}]8;;\u{1b}\\", "\u{1b}(B", "\u{1b}7",
                "\\u001b[0m", "\\e[0m", "&#x1b;[0m",
            ]),
            name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            sep in proptest::sample::select(vec![": ", "=", "=\"", " ", "%3D", "%3A"]),
        ) {
            let line = format!("{before}{name}{after}{sep}ZqSecret9 ok");
            let s = scrub_text(&line);
            let alone = scrub_text(&format!("{name}{sep}ZqSecret9 ok"));
            proptest::prop_assert!(
                zq_words(&s).is_subset(&zq_words(&alone)),
                "{:?} -> {:?} (alone {:?})", line, s, alone
            );
        }

        /// A credential's name right after percent escapes is read as the
        /// name, its value hidden as it would be alone.
        #[test]
        fn a_name_after_a_percent_escape_hides_its_value(
            before in proptest::collection::vec(proptest::sample::select(vec![
                "x=", "%3D", "%26", "%2F", "%20", "%3A", "%3F", "%0A", "%2526", "\\u0026",
                "\\u003d", "%u0026", "\\U002F", "%252526", "%25252526", "%5Cu0026", "\\x26", "\\046",
                "%2525252526", "\\\\u0026", "%5C%5Cu0026", "%5Cx26", "\\n", "\\t", "\\/", "\\46",
                "&#38;", "&#x26;", "&amp;", "&#92;n", "&bsol;t", "&percnt;26", "&amp;#38;", "&#38",
                "%26#92;n", "%2526#92;n", "\\x26#92;n", "%26bsol;n", "&#00000038", "&#x00026;",
                "&#x00026", "&#x26", "&#X2F", "%26#x26", "&#x0", "&#x5c;n", "&#x26;#92;n",
                "&amp", "&AMP;", "&apos;", "&ThinSpace;", "&nbsp",
            ]), 1..4),
            name in proptest::sample::select(
                [CREDENTIAL_NAMES, CREDENTIAL_PARTS, &["bearer", "Bearer"]].concat(),
            ),
            sep in proptest::sample::select(vec![": ", "=", "=\"", " ", "%3D", "%3A", "%3d", "%253D"]),
            value in proptest::sample::select(vec![
                "ZqSecret9", "https://ZqHost9.example/ZqPath9", "://ZqHost9/ZqPath9",
            ]),
        ) {
            let line = format!("{}{name}{sep}{value} ok", before.concat());
            let s = scrub_text(&line);
            let alone = scrub_text(&format!("{name}{sep}{value} ok"));
            proptest::prop_assert!(
                zq_words(&s).is_subset(&zq_words(&alone)),
                "{:?} -> {:?} (alone {:?})", line, s, alone
            );
        }

        /// The strict reading only ever hides more: no word shows that the
        /// usual reading hides.
        #[test]
        fn the_strict_reading_hides_only_more(
            parts in proptest::collection::vec(proptest::sample::select(vec![
                "://", "a://", "h/", "?", "&", "#", "=", ":", "\"", " ", "\n", "\u{3000}", "%3D", "%26",
                "%25", "%5C", "\\", "u0026", "x26", "magnet:?", "magnet%3A", "[::1]", "%20", "+",
                "Bearer", "token", "sid", "user", "key", "Zq0", "ZqA9", "&#32;", "&nbsp;", "&quot;",
                "&amp;", "&#92;", "&#", ";", "\u{1b}[0m", "\u{1b}[", "'", "[ ", " ]",
                "%26#92;", "&apos;", "&#0", "&quot", "\u{1b}]0;t\u{7}", "\u{1b}(B", "\u{1b}", "\u{1b}]0;\u{e9}\u{7}", "\u{e9}",
                "\\\"", "\\'", "\u{201c}", "`", "(", ">", "{", "&#61;", "&equals;", "&a;", "&#;", "\\t", "\\E",
                "\\U0000001b", "\u{a0}", "\u{b}", "\\/", "&#47;", "q7", "%2526%2361%3B",
            ]), 0..30),
        ) {
            let text = parts.concat();
            let words = |s: &str| -> std::collections::BTreeSet<String> {
                s.split(|c: char| !c.is_alphanumeric() && c != '_')
                    .filter(|w| !w.is_empty() && *w != "redacted" && *w != "hidden")
                    .map(String::from)
                    .collect()
            };
            let merged = scrub_text_slow(&text);
            let usual = scrub_text_slow_once(&text, hide_hidden_schemes);
            proptest::prop_assert!(words(&merged).is_subset(&words(&usual)), "{:?}: {:?} vs {:?}", text, merged, usual);
            // Nor more than the first level's merge alone.
            let first = match wide::needs_strict(&text, 1) {
                true => only_more(
                    &usual,
                    &wide::strictly(1, || scrub_text_slow_once(&text, hide_hidden_schemes)),
                ),
                false => usual,
            };
            proptest::prop_assert!(words(&merged).is_subset(&words(&first)), "{:?}: {:?} vs {:?}", text, merged, first);
            // Nor more than the first two levels' merge.
            let second = match wide::needs_strict(&text, 2) {
                true => only_more(
                    &first,
                    &wide::strictly(2, || scrub_text_slow_once(&text, hide_hidden_schemes)),
                ),
                false => first,
            };
            proptest::prop_assert!(words(&merged).is_subset(&words(&second)), "{:?}: {:?} vs {:?}", text, merged, second);
        }

        /// A quoted credential's name, however its quotes, padding and
        /// separator are written and whatever control sequence parts it,
        /// hides its value as the plain form does.
        #[test]
        fn a_decorated_name_hides_its_value_as_the_plain_one(
            name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            quote in proptest::sample::select(vec![
                "",
                "\"", "'", "\\\"", "\\'", "\\\\\\\"", "\u{201c}", "`", "&quot;", "\\u0022", "&#34;",
            "\u{300c}", "\u{300e}"]),
            control in proptest::prop_oneof![
                proptest::sample::select(vec!["", "\u{1b}[0m", "\\x1b[1m", "&#27;[0m", "\\E[0m", "\\U0000001b[0m", "\\0033[0m", "\u{9b}0m", "\\x1b]0;t\\x07", "\\x1b]0;t\\x1b\\\\", "\u{1b}]0;t\u{1b}\\", "&#27;]0;t&#27;&#92;", "\\x1b]0;t\\a", "\u{1b}", "&#27;", "\\u001b", "\u{200b}", "\u{ad}", "\u{61c}", "\u{3164}", "\u{e0041}", "&shy;", "&#8203;", "%E2%80%8B", "\\u200b"]).prop_map(String::from),
                escaped_osc("(0;[a-z]{1,4}|8;;)"),
            ],
            at in 0usize..16,
            pad in proptest::sample::select(vec!["", " ", "\u{a0}", "&nbsp;", "&#32;", "\u{b}", "\\t", "\\u00a0", "\\n", "+", "%20", "%09", "&#x3d"]),
            sep in proptest::sample::select(vec![":", "=", " : ", "&#61;", "&equals;", "&colon;", "&#x3a;", "&#x3a ", "=>", " => ", "\u{ff1d}", "\u{ff1a}", "\u{fe66}", "\u{a789}"]),
            bare in proptest::bool::ANY,
        ) {
            // A lone ESC starts a two-byte sequence with the ASCII character
            // after it, so it stands at the name's end, before a separator
            // that isn't ASCII.
            let lone = matches!(control.as_str(), "\u{1b}" | "&#27;" | "\\u001b");
            let (at, quote, pad, sep) = match lone {
                true => (name.len(), "", "", ["\u{ff1d}", "\u{ff1a}", "\u{fe66}", "\u{a789}"][at % 4]),
                false => (at.min(name.len()), quote, pad, sep),
            };
            let (a, b) = name.split_at(at);
            // Bare, with nothing else on the line to read further.
            let (x, ok) = if bare { ("", "") } else { ("x ", " ok") };
            let line = format!("{x}{quote}{a}{control}{b}{pad}{quote}{sep}{quote}ZqSecret9{quote}{ok}");
            let s = scrub_text(&line);
            let plain = scrub_text(&format!("x \"{name}\": \"ZqSecret9\" ok"));
            proptest::prop_assert!(
                zq_words(&s).is_subset(&zq_words(&plain)),
                "{:?} -> {:?} (plain {:?})", line, s, plain
            );
        }

        /// A credential's name in brackets, or written as a key before `=>`,
        /// hides its value as the plain form does, however the value starts.
        #[test]
        fn a_framed_name_hides_its_value_as_the_plain_one(
            before in "([a-z]{1,5})?",
            name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            frame in proptest::sample::select(vec![
                ("", ""), ("[", "]"), ("<", ">"), ("(", ")"), ("{", "}"), ("\"", "\""), ("'", "'"),
                ("\u{300c}", "\u{300d}"), ("\u{300e}", "\u{300f}"), ("\u{ff62}", "\u{ff63}"),
                ("[[", "]]"), ("<<", ">>"), ("<", "/>"),
            ]),
            index in proptest::sample::select(vec!["", "[]", "[0]", "[0][1]", "[a][b][c]"]),
            pad in proptest::sample::select(vec!["", "+", " +"]),
            sep in proptest::sample::select(vec![
                "=", ": ", "=>", " => ", " = ", " -> ", "->", "\u{ff1d}", "\u{ff1a} ", "\u{fe66}", "\u{a789}",
            ]),
            between in proptest::prop_oneof![
                proptest::strategy::Just(String::new()),
                escaped_osc(URL_OSC),
            ],
            value in proptest::sample::select(vec!["ZqSecret9", "\"ZqSecret9\"", "'ZqSecret9'", "\"\"ZqSecret9"]),
            bare in proptest::bool::ANY,
        ) {
            let (open, close) = frame;
            // Unframed, the name stands on its own; unframed or quoted, it may
            // carry indexes.
            let gap = if open.is_empty() { " " } else { "" };
            let index = if matches!(open, "" | "\"" | "'") { index } else { "" };
            // Bare, with nothing else on the line to read further.
            let (x, gap, ok) = match bare {
                true => ("", if before.is_empty() { "" } else { gap }, ""),
                false => ("x ", gap, " ok"),
            };
            let line = format!("{x}{before}{gap}{open}{name}{index}{pad}{close}{sep}{between}{value}{ok}");
            let s = scrub_text(&line);
            let plain = scrub_text(&format!("x \"{name}\": \"ZqSecret9\" ok"));
            proptest::prop_assert!(
                zq_words(&s).is_subset(&zq_words(&plain)),
                "{:?} -> {:?} (plain {:?})", line, s, plain
            );
        }

        /// A credential's name glued to its separator, or with stray quotes
        /// or space before it, hides its value as the plain form does.
        #[test]
        fn a_glued_name_hides_its_value_as_the_plain_one(
            before in "([a-z]{1,5} )?",
            name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            sep in proptest::sample::select(vec![
                "=", ":", "=>", "->", "-->", "--->", "- >", " -> ", "\u{2192}", "\u{21d2}", "\u{2212}>", "\u{2010}>",
            ]),
            value in proptest::sample::select(vec!["ZqSecret9", "\"ZqSecret9\"", "'ZqSecret9'"]),
            tail in proptest::sample::select(vec!["", " ok"]),
            quotes in proptest::collection::vec(proptest::sample::select(vec!["\"", "'", " "]), 0..3),
        ) {
            // With stray quotes, or space, between the name and its separator.
            let line = format!("{before}{name}{}{sep}{value}{tail}", quotes.concat());
            let s = scrub_text(&line);
            let plain = scrub_text(&format!("x \"{name}\": \"ZqSecret9\" ok"));
            proptest::prop_assert!(
                zq_words(&s).is_subset(&zq_words(&plain)),
                "{:?} -> {:?} (plain {:?})", line, s, plain
            );
        }

        /// A credential's name followed, in any order, by its closing
        /// quote, closing brackets, indexes, padding and space, then
        /// perhaps an ESC in any spelling, then a separator in any form,
        /// hides its value as the plain form does, however the value starts.
        #[test]
        fn a_name_decorated_in_any_order_hides_its_value(
            before in "([a-z]{1,5} )?[\\[\"'({<]{0,2}",
            name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            decoration in proptest::collection::vec(proptest::sample::select(vec![
                "\"", "'", "]", ">", ")", "}", "/>", "[0]", "[a]", "[]", " ", "+",
            ]), 0..5),
            esc in proptest::sample::select(vec![
                "", "\u{1b}", "&#27;", "\\u001b", "\\x1b", "\\e", "\\033", "\u{1b}[&#32;", "\u{1b}[&nbsp;", "\u{9b}",
            ]),
            // What may stand between the ESC and the separator.
            between in proptest::sample::select(vec![
                "", "", " ", "\"", "+", ")", "&#27;", "\u{1b}", "[", "(", "[1;", "[0;&#32;", "&#32;", "&nbsp;", "(&#32;",
                "&quot;",
            ]),
            reference in (0usize..4, 0usize..6, proptest::bool::ANY, proptest::bool::ANY)
                .prop_map(|(nest, zeros, hex, semicolon)| {
                    let end = if semicolon { ";" } else { "" };
                    match hex {
                        true => format!("&{}#x{}1b{end}", "amp;".repeat(nest), "0".repeat(zeros)),
                        false => format!("&{}#{}27{end}", "amp;".repeat(nest), "0".repeat(zeros)),
                    }
                }),
            percent in (0usize..4).prop_map(|nest| format!("%{}1B", "25".repeat(nest))),
            pick in 0usize..3,
            sep in proptest::sample::select(vec![
                "=", ": ", " = ", "=>", "->", "-->", "- >", "\u{2192}", "\u{2212}>", "\u{ff1a}", "\u{ff1d}",
                "-\u{ff1e}", " -\u{fe65} ", "=\u{ff1e}", " \u{ff1e} ", "---->", " ------> ", "\u{2010}\u{2010}\u{2010}\u{2010}>",
                "&#61;", "\\u003d", "&colon;", "-&gt;", "&#45;&gt;", "&#8594;", "&rarr;", "%E2%86%92", "\\u2192", "-&#xff1e;", "%2D%3E", "\\x2d\\x3e",
            ]),
            lead in proptest::sample::select(vec![
                "", " ", "+", "%20", "+ ", "\u{9b}&nbsp;", "&nbsp;", "\u{1b}[0m", "\u{1b}[&#32;", "\u{1b}[&nbsp;",
                " --> ", "------------> ", "\u{1b}&#32;", "\u{1b}(&nbsp;", "&#27;&#32;", "\u{1b}&quot;",
            ]),
            value in proptest::prop_oneof![
                proptest::sample::select(vec!["ZqSecret9", "\"ZqSecret9\"", "'ZqSecret9'"]).prop_map(String::from),
                // An OSC's body with its ESC missing, then the value.
                (URL_OSC, proptest::sample::select(vec!["\u{7}", "\\x07", "\\a", "\\u0007", "\u{1b}\\", "%1B%5C"]))
                    .prop_map(|(body, end)| format!("]{body}{end}ZqSecret9")),
            ],
            bare in proptest::bool::ANY,
        ) {
            // The ESC stands straight before the separator, in one spelling.
            let esc = match pick {
                _ if esc.is_empty() => String::new(),
                0 => esc.to_string(),
                1 => reference,
                _ => percent,
            };
            // With an ESC, perhaps something before the separator.
            // (once: a spelling with its own `[` has had its in-between bytes).
            let esc = match esc.is_empty() || esc.contains('[') {
                true => esc,
                false => format!("{esc}{between}"),
            };
            let sep = if esc.is_empty() { sep } else { sep.trim_start() };
            let (x, ok) = if bare { ("", "") } else { ("x ", " ok") };
            let line = format!("{x}{before}{name}{}{esc}{sep}{lead}{value}{ok}", decoration.concat());
            let s = scrub_text(&line);
            let plain = scrub_text(&format!("x \"{name}\": \"ZqSecret9\" ok"));
            proptest::prop_assert!(
                zq_words(&s).is_subset(&zq_words(&plain)),
                "{:?} -> {:?} (plain {:?})", line, s, plain
            );
        }

    }

    proptest::proptest! {
        // More cases: its joiners and frames come in many forms.
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(4096))]

        /// A credential's name, then an ESC in any spelling and what a
        /// control sequence may hold, then its separator, hides its value as
        /// the plain form does.
        #[test]
        fn a_control_sequence_s_bytes_before_a_separator_hide_nothing(
            name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            esc in proptest::sample::select(vec!["\u{1b}", "&#27;", "\\u001b", "\\x1b", "%1B", "\\033"]),
            // A CSI's introducer and parameters, or only intermediates.
            bytes in proptest::prop_oneof![
                proptest::strategy::Strategy::boxed("\\[[0-9;?<]{0,12}[ \"+)]{0,2}"),
                proptest::strategy::Strategy::boxed("[ \"+)(]{0,12}"),
                // References for space or for such bytes, with no `[`.
                proptest::strategy::Strategy::boxed("\\(?(&#32;|&nbsp;|&#x20;|&#34;|&quot;|&amp;|&#43;){1,2}"),
            ],
            sep in proptest::sample::select(vec!["=", ":", "->", "&#61;", "%3A"]),
        ) {
            let line = format!("x {name}{esc}{bytes}{sep}ZqSecret9 ok");
            let s = scrub_text(&line);
            let plain = scrub_text(&format!("x \"{name}\": \"ZqSecret9\" ok"));
            proptest::prop_assert!(
                zq_words(&s).is_subset(&zq_words(&plain)),
                "{:?} -> {:?} (plain {:?})", line, s, plain
            );
        }

        /// A credential's value that opens with an OSC's body, its ESC
        /// missing, shows nothing of the value after the OSC's terminator.
        #[test]
        fn a_value_after_a_broken_osc_hides(
            name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            sep in proptest::sample::select(vec![":", "=", ": ", " = "]),
            body in proptest::prop_oneof![
                proptest::strategy::Strategy::boxed(URL_OSC),
                proptest::strategy::Strategy::boxed("0;[a-z]{1,6}"),
            ],
            end in proptest::sample::select(vec!["\u{7}", "\\a", "\\x07", "\\u0007"]),
            tail in proptest::sample::select(vec!["", " ok"]),
        ) {
            let line = format!("{name}{sep}]{body}{end}ZqSecret9{tail}");
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }

        /// A `Bearer` token after an escaped OSC, in any of its forms, shows
        /// nothing.
        #[test]
        fn a_bearer_token_after_an_escaped_osc_hides(
            word in proptest::sample::select(vec!["Bearer", "bearer"]),
            osc in escaped_osc(URL_OSC),
            token in proptest::sample::select(vec!["ZqTok9", "a.ZqTok9-x", "ab\\/ZqTok9"]),
        ) {
            let line = format!("{word}{osc}{token} ok");
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }

        /// A `Bearer` token shows nothing, however it's framed, glued on or
        /// set off.
        #[test]
        fn a_bearer_token_hides_however_it_is_framed(
            before in proptest::prop_oneof![
                proptest::strategy::Strategy::boxed("([a-z]{1,3}[0-9]?)?"),
                proptest::strategy::Strategy::boxed(
                    proptest::sample::select(vec!["pw", "key", "sid", "token"]).prop_map(String::from),
                ),
            ],
            word in proptest::sample::select(vec!["Bearer", "bearer", "BEARER"]),
            inner in proptest::sample::select(vec!["", "\u{1b}[0m", "\\x1b[1m"]),
            at in 0usize..7,
            // Escaped OSCs weighted up: their forms are many.
            joiner in proptest::prop_oneof![
                1 => proptest::sample::select(vec![
                    "", " ", ": ", "=", "&#32;", "\u{a0}", "\\t", "\u{1b}[0m", "\\x1b[0m", "\\E[0m",
                    "\\U0000001b[0m", "&a;", "&#;", "&#x;", "\"\" ", "->", "-->", " - > ", "\u{2192}",
                    "\u{1b}[&nbsp;", "\u{1b}[&#32;", "\u{1b}[0;&nbsp;",
                ]).prop_map(String::from),
                3 => escaped_osc(URL_OSC),
            ],
            frame in proptest::sample::select(vec![
                ("", ""), ("\"", "\""), ("'", "'"), ("(", ")"), ("<", ">"), ("{", "}"), ("[", "]"),
                ("\u{201c}", "\u{201d}"), ("`", "`"), ("&#91;", "&#93;"), ("\\\"", "\\\""),
            ]),
            token in proptest::sample::select(vec!["ZqTok9", "ab\\/ZqTok9", "ab&#47;ZqTok9", "[::1]/ZqTok9", "a.ZqTok9-x", "a b ZqTok9"]),
            tail in proptest::sample::select(vec!["", "ZqTail9", "%20ZqTail9"]),
        ) {
            let (open, close) = frame;
            // With neither a joiner nor a frame, a space joins them.
            let joiner = if joiner.is_empty() && open.is_empty() { " ".to_string() } else { joiner };
            // Spaces inside only where a quote frames it.
            let token = match matches!(open, "\"" | "'" | "\u{201c}" | "`" | "\\\"") {
                true => token.to_string(),
                false => token.replace(' ', "."),
            };
            let (w1, w2) = word.split_at(at.min(word.len()));
            let line = format!("{before}{w1}{inner}{w2}{joiner}{open}{token}{close}{tail} ok");
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }

    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(1024))]

        /// A `Bearer` token in brackets whose closer is out of reach is still
        /// hidden whole, and what follows its next space shows.
        #[test]
        fn a_long_bracketed_bearer_token_hides_whole(
            frame in proptest::sample::select(vec![("[", "]"), ("(", ")"), ("<", ">"), ("{", "}")]),
            len in 64usize..140,
        ) {
            let (open, close) = frame;
            let line = format!("x Bearer {open}{}ZqTok9{close} next", "a".repeat(len));
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty() && s.ends_with(" next"), "{:?} -> {:?}", line, s);
        }

        /// The text the third level reads maps each of its bytes back to a
        /// character of the line, in order, and its end to the line's end.
        #[test]
        fn the_third_level_s_text_maps_back_in_order(
            parts in proptest::collection::vec(proptest::sample::select(vec![
                "a", " ", "\u{e9}", "\u{201c}", "\u{a0}", "`", "\u{1b}[0m", "\u{1b}]0;\u{e9}\u{7}", "\\x1b[1m",
                "%26", "%2526%2361%3B", "&#61;", "&#x26", "&a;", "\\\"", "\\u00e9", "\\U0001F600", "&#;", "\\",
            ]), 0..24),
        ) {
            let text = parts.concat();
            if let Some((seen, map, joins)) = wide::strictly(3, || wide::normalised(&text)) {
                proptest::prop_assert_eq!(joins.len(), seen.len() + 1);
                proptest::prop_assert_eq!(map.len(), seen.len() + 1);
                proptest::prop_assert_eq!(map[seen.len()], text.len());
                proptest::prop_assert!(map.windows(2).all(|w| w[0] < w[1]), "{:?}: {:?}", text, map);
                proptest::prop_assert!(
                    (0..=seen.len()).filter(|&i| seen.is_char_boundary(i)).all(|i| text.is_char_boundary(map[i])),
                    "{:?}: {:?}", text, map
                );
            }
        }

        /// The pass that hides the rest of a URL whose start is hidden only
        /// ever hides more: no word shows that the scrubber without it hides.
        #[test]
        fn hiding_a_url_s_rest_hides_only_more(
            text in "(://|\\[redacted\\]|\\[hidden\\]|magnet:\\?|magnet%3A%3F|&tr=|token: |=\"|@|\\[::1\\]|\n|\u{2028}| |a|Zq0|/|:){0,40}",
        ) {
            let words = |s: &str| -> std::collections::BTreeSet<String> {
                s.split(|c: char| !c.is_alphanumeric() && c != '_')
                    .filter(|w| !w.is_empty() && *w != "redacted" && *w != "hidden")
                    .map(String::from)
                    .collect()
            };
            let with = scrub_text_slow(&text);
            let without = scrub_text_slow_with(&text, |s| s.to_string());
            proptest::prop_assert!(words(&with).is_subset(&words(&without)), "{:?}: {:?} vs {:?}", text, with, without);
        }

        #[test]
        fn planted_secrets_never_get_through(
            before in proptest::prop_oneof!["[ -~]{0,40}", junk(), junk().prop_map(|j| format!("{j}://@"))],
            after in "[ -~]{0,40}",
            scheme in "(https?|udp|ftp)",
            secret in "[A-Za-z0-9]{6,20}",
            // URL syntax inside a raw password (review): one kind at a
            // time, or a `/` and a hard stop after a `:` or `@`, and
            // (X-log-url-redact-2) a hard stop or line break with a `://`
            // before or after it.
            syntax in proptest::prop_oneof![
                "[:/@?#,')\\[\\]]{1,4}",
                "[:/@?#]{0,3}://[a-z:/@]{0,4}",
                "[ \"<>`]{1,3}",
                "[:@]{1,2}/[ \"<>`]{1,2}",
                "[ \"<>`\n\r\t]{1,3}(://)?[@ ]{0,2}",
                "(://)?[\n\r]{1,2}[:/@ ]{0,2}",
                "[@:]{0,2}://[ \"\n]{1,2}",
            ],
            // With nothing marking the userinfo: no line break (a URL at a
            // line's end with an address on the next can't be told apart;
            // decisions file).
            bare in "[/ \"<>`,')\\]?#]{1,3}",
            // URL forms without a raw `://`.
            sep in "(://|:%2F%2F|%3A%2F%2F|%3a//|:\\\\/\\\\/|:%2F/|%253A%252F%252F)",
        ) {
            let passkey = format!("Zq{secret}90{secret}");
            let secret = format!("Zq{secret}9");
            for (text, secret) in [
                (format!("{before}{scheme}://u:{secret}@host.example/x{after}"), &secret),
                (format!("{before}{scheme}://host.example/a?passkey={secret}{after}"), &secret),
                (format!("{before}{scheme}://host.example/a?x=1&passkey={secret}&y{after}"), &secret),
                (format!("{before}{scheme}://host.example/ann/{passkey}/announce{after}"), &passkey),
                (format!("{before}{scheme}://host.example/dl/{passkey}.torrent{after}"), &passkey),
                (format!("{before}{scheme}://host.example/{scheme}://{passkey}/announce{after}"), &passkey),
                (format!("{before}{scheme}://host.example/dl/{passkey}{scheme}://x{after}"), &passkey),
                (format!("{before}{scheme}://u:{secret}{syntax}@host.example/x{after}"), &secret),
                (format!("{before}{scheme}://u:{syntax}{secret}@host.example/x{after}"), &secret),
                (format!("{before}{scheme}://u:{syntax}{secret}{syntax}@host.example/x{after}"), &secret),
                (format!("{before}{scheme}://u%3A{syntax}{secret}{syntax}@host.example/x{after}"), &secret),
                (format!("{before}{scheme}://{bare}{secret}{bare}@host.example/x{after}"), &secret),
                (format!("{before}{scheme}{sep}u:{secret}@host.example/x{after}"), &secret),
                (format!("{before} //u:{syntax}{secret}@host.example/x{after}"), &secret),
                (format!("{before} {scheme}:/u:{secret}@host.example/x{after}"), &secret),
            ] {
                let s = scrub_text(&text);
                proptest::prop_assert!(!s.contains(secret.as_str()), "{} -> {}", text, s);
            }
        }

        #[test]
        fn debug_values_and_magnets_keep_no_secret(
            name in "(token|sig|a|passkey|x)",
            field in "(query|fragment)",
            scheme in "(https?|udp|ftp|ws)",
            host in "([a-z]{2,8}\\.example|\\[::1\\])(:[0-9]{2,5})?",
            secret in "[A-Za-z0-9]{6,20}",
            glue in "(|=|&|\\.|,|'|\\(|\\)|\\]|\\})",
        ) {
            let secret = format!("Zq{secret}9");
            let debug = format!(r#"{field}: Some("{name}={secret}{glue}{scheme}://{host}/a")"#);
            let s = scrub_text(&debug);
            proptest::prop_assert!(!s.contains(&secret), "{} -> {}", debug, s);
            let magnet = format!(
                "x magnet:?xt=urn:btih:abc&dn={secret}{glue}&tr={scheme}://{host}/announce y"
            );
            let s = scrub_text(&magnet);
            proptest::prop_assert_eq!(&s, "x magnet:[redacted] y", "{}", magnet);
        }

        #[test]
        fn a_credential_s_value_keeps_its_secret(
            name in "(token|password|passkey|api_key|Authorization|sig|secret|key)",
            glue in "(:|=|%3A|%3D|: |=\"|: \"|: Some\\(\")",
            // What the value starts with: an encoded or escaped `//`, a
            // scheme and `:/`, a `Bearer` chain, a field's name.
            lead in "(|%2F%2F|%252F%252F|\\\\/\\\\/|http:/|https%3A%2F%2F|https:\\\\/\\\\/h\\\\/|Bearer |pass:|user:username:\"|key%3A|x%3D)",
            before in "(|Bearer |x |https://h/|magnet:\\?xt=a&tr=|//@)",
            secret in "[A-Za-z0-9]{6,20}",
            after in "(| ok|\" }|&n=1)",
        ) {
            let secret = format!("Zq{secret}9");
            let text = format!("{before}{name}{glue}{lead}{secret}{after}");
            let s = scrub_text(&text);
            proptest::prop_assert!(!s.contains(&secret), "{:?} -> {:?}", text, s);
        }

        #[test]
        fn magnets_keep_no_secret(
            before in "[ -~]{0,20}",
            scheme in "(https?|udp|ftp)",
            secret in "[A-Za-z0-9]{6,20}",
            // A raw space or line break in a magnet (X-log-url-redact-2).
            ws in "[ \t\n\r]{1,2}",
            tail in "(| ok|&tr=udp://trk.invalid/a ok|&tr=http://u:p@trk.invalid/a ok)",
            soft in "[,)\\]'}(\\[]",
            host in "([a-z]{2,8}\\.example|\\[::1\\]\\]?)(:[0-9]{2,5})?",
        ) {
            let secret = format!("Zq{secret}9");
            for text in [
                format!("{before}magnet:?xt=urn:btih:abc&dn=A{ws}{secret}{tail}"),
                format!("{before}magnet:?xt=urn:btih:abc&tr={scheme}://trk.invalid/a{ws}{secret}&dn=x{tail}"),
                format!("{before}magnet:?xt=urn:btih:abc&kt=a{ws}{secret}{tail}"),
                // Inside a `://` URL, ended there by a soft end.
                format!("{before}{scheme}://{host}/add?uri=magnet:?xt=urn:btih:abc&dn=A{soft}{secret}{tail}"),
                format!("{before}{scheme}://{host}/x{soft}magnet:?xt=urn:btih:abc&dn=A{soft}{secret}{tail}"),
                // Percent-encoded, and escaped in a `Debug` string.
                format!("{before}magnet%3A%3Fxt%3Durn%3Abtih%3Aabc%26dn%3D{secret}{tail}"),
                format!("{before}magnet%3A?xt=urn:btih:abc&dn=A{soft}{secret}{tail}"),
                format!(r#"{before}Custom("magnet:?xt=urn:btih:abc&dn=a\"{secret}\" b"){tail}"#),
            ] {
                let s = scrub_text(&text);
                proptest::prop_assert!(!s.contains(&secret), "{:?} -> {:?}", text, s);
                proptest::prop_assert!(!s.contains("trk.invalid"), "{:?} -> {:?}", text, s);
            }
            // A malformed IPv6 literal before a passkey.
            let passkey = format!("{secret}0{secret}x");
            let text = format!("{before}{scheme}://h/x?u={scheme}://[::1]]:80/ann/{passkey}/announce y");
            let s = scrub_text(&text);
            proptest::prop_assert!(!s.contains(&passkey), "{:?} -> {:?}", text, s);
        }

        #[test]
        fn a_url_after_junk_in_a_path_keeps_no_secret(
            junk in junk(),
            scheme in "(https?|udp|ftp)",
            secret in "[A-Za-z0-9]{6,20}",
        ) {
            let secret = format!("Zq{secret}9");
            for (url, form) in [
                (format!("{scheme}://h/{junk}{scheme}://u:{secret}@host.example/x"), Form::Absolute),
                (format!("{scheme}://a@h/{junk}{scheme}://u:{secret}@host.example/x"), Form::Absolute),
                (format!("/{junk}{scheme}://u:{secret}@host.example/x"), Form::Request),
                (format!("{junk}{scheme}://u:{secret}@host.example/x"), Form::Absolute),
            ] {
                let s = scrub(&url, form);
                proptest::prop_assert!(!s.contains(&secret), "{} {:?} -> {}", url, form, s);
            }
        }

        #[test]
        fn scrubbing_never_panics_on_url_tokens(
            text in "(://|\\[|\\]|::|@|/|\\?|#|é|ü|a|0|magnet:|magnet%3A|magnet%253A|path: \"|fragment: Some\\(\"|\"| ){0,60}",
        ) {
            let _ = scrub_text(&text);
            let _ = scrub(&text, Form::Absolute);
            let _ = scrub(&text, Form::Request);
        }

        #[test]
        fn scrub_text_never_panics(text in "\\PC{0,200}") {
            let _ = scrub_text(&text);
            let _ = scrub(&text, Form::Absolute);
            let _ = scrub(&text, Form::Request);
        }
    }

    #[test]
    fn scrubbing_never_panics_on_odd_input() {
        for s in [
            "",
            "?",
            "#",
            "://",
            "a://",
            "magnet:",
            "ß://ü?ä=ö#",
            "http://[::1]:80/?a",
            "&&==??",
            "token=\"",
            "token: '",
            "key =",
            "Bearer ",
            "a://@",
            "https://@/@",
            "a://[::://",
        ] {
            let _ = scrub(s, Form::Absolute);
            let _ = scrub(s, Form::Request);
            let _ = scrub_text(s);
        }
        // A multi-byte character where the IPv6 look-ahead ends (review).
        for pad in 60..66 {
            let s = format!("see http://[{}é ü", "a".repeat(pad));
            let _ = scrub_text(&s);
        }
    }

    /// [`scrub_text`] as it was before the reading by names (see `named`).
    fn scrub_text_before(text: &str) -> String {
        match plain_line(text) {
            true => scrub_text_floor(text),
            false => scrub_text_slow(text),
        }
    }

    /// Characters a viewer doesn't show.
    const UNSHOWN: [char; 9] = [
        '\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}', '\u{ad}', '\u{fff9}',
        '\u{fffa}', '\u{fffb}',
    ];

    /// `c` in one of the forms a log line may hold it in.
    fn written(c: char, how: usize) -> String {
        let v = u32::from(c);
        match how % 9 {
            0 => format!("\\u{v:04x}"),
            1 => format!("\\u{{{v:x}}}"),
            2 => format!("&#{v};"),
            3 => format!("&#x{v:X};"),
            4 if v < 0x80 => format!("%{v:02X}"),
            5 if v < 0x80 => format!("\\x{v:02x}"),
            6 if v < 0x100 => format!("\\{v:03o}"),
            7 => format!("\\U{v:08x}"),
            _ => format!("\\u{v:04X}"),
        }
    }

    /// `c` as above, then the first character of that in such a form again
    /// `depth` times over.
    fn written_over(c: char, hows: &[usize]) -> String {
        let mut out = written(c, hows.first().copied().unwrap_or(0));
        for &how in hows.iter().skip(1) {
            let first = out.chars().next().unwrap_or('\\');
            out = format!("{}{}", written(first, how), &out[first.len_utf8()..]);
        }
        out
    }

    /// One part of what may stand between a credential's name and its
    /// value that sets the two apart, and is more than the plain forms.
    fn apart() -> impl Strategy<Value = String> {
        proptest::prop_oneof![
            proptest::sample::select(vec!["=>", "->", ">", "-->", "=:", "]:", ")="])
                .prop_map(String::from),
            // Symbols and punctuation outside ASCII.
            proptest::prop_oneof![
                0x2010u32..0x2016,
                0x2190u32..0x2200,
                0x2200u32..0x2300,
                0x2794u32..0x27c0,
                0x27f0u32..0x2800,
                0x2900u32..0x2980,
                0x2b00u32..0x2b74,
                0xff01u32..0xff10,
                0xff1au32..0xff21,
            ]
            .prop_map(|v| char::from_u32(v).map(String::from).unwrap_or_default()),
            // Characters outside the printable range.
            proptest::prop_oneof![1u32..9, 11u32..13, 14u32..32, 0x7fu32..0xa0]
                .prop_map(|v| char::from_u32(v).map(String::from).unwrap_or_default()),
            // Any character but a space, a letter or a digit, in
            // any way, over and over.
            (
                proptest::prop_oneof![
                    0x21u32..0x30,
                    0x3au32..0x41,
                    0x5bu32..0x5c,
                    0x5du32..0x61,
                    0x7bu32..0x7f,
                    0x2190u32..0x21ff
                ],
                proptest::collection::vec(0usize..9, 1..4),
            )
                .prop_map(|(v, hows)| written_over(char::from_u32(v).unwrap_or('='), &hows)),
            // Runs that begin with one of those.
            (
                proptest::sample::select(vec![
                    "\u{1b}", "\\x1b", "\\e", "\\033", "\\u001b", "&#27;", "%1B", "\\u{1b}"
                ]),
                proptest::sample::select(vec![
                    "[0m",
                    "[1;31m",
                    "]0;t\u{7}",
                    "]8;;\\x07",
                    "(B",
                    "",
                    "[K"
                ]),
            )
                .prop_map(|(a, b)| format!("{a}{b}")),
        ]
    }

    /// One part that stands between a name and its value without setting
    /// them apart.
    fn filler() -> impl Strategy<Value = String> {
        proptest::prop_oneof![
            proptest::sample::select(vec![" ", "\"", "'", "\t", "  "]).prop_map(String::from),
            proptest::sample::select(UNSHOWN.to_vec()).prop_map(String::from),
            (proptest::sample::select(vec![' ', '\t']), 0usize..9)
                .prop_map(|(c, how)| written(c, how)),
        ]
    }

    /// A credential's name, in any case, perhaps with characters a viewer
    /// doesn't show or one outside the printable range inside it.
    fn a_name() -> impl Strategy<Value = String> {
        (
            proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            proptest::collection::vec(proptest::bool::ANY, 16),
            proptest::option::of((
                0usize..16,
                proptest::prop_oneof![
                    proptest::sample::select(UNSHOWN.to_vec()).prop_map(String::from),
                    proptest::sample::select(vec![
                        "\u{1b}[0m",
                        "\\x1b[1m",
                        "\u{7}",
                        "\u{1}",
                        "&zwj;",
                        "\\u200b"
                    ])
                    .prop_map(String::from),
                ],
            )),
        )
            .prop_map(|(name, upper, inside)| {
                let mut out: String = name
                    .chars()
                    .zip(upper.iter().cycle())
                    .map(|(c, &u)| if u { c.to_ascii_uppercase() } else { c })
                    .collect();
                if let Some((at, what)) = inside {
                    let at = 1 + at % out.len().max(1);
                    if at < out.len() {
                        out.insert_str(at, &what);
                    }
                }
                out
            })
    }

    /// A value: a secret's word, perhaps with something a viewer doesn't
    /// show or a space in another form inside it and a second word after.
    fn a_value() -> impl Strategy<Value = String> {
        (
            "Zq[A-Za-z0-9]{3,10}",
            proptest::option::of((
                proptest::prop_oneof![
                    proptest::sample::select(UNSHOWN.to_vec()).prop_map(String::from),
                    (proptest::sample::select(vec![' ', '\t']), 0usize..9)
                        .prop_map(|(c, how)| written(c, how)),
                    proptest::sample::select(vec!["&amp;#32;", "%20", "\\040"])
                        .prop_map(String::from),
                    proptest::sample::select(vec![",", ";", "&", ",!", ";?", "&#"])
                        .prop_map(String::from),
                ],
                "Zq[A-Za-z0-9]{3,10}",
            )),
        )
            .prop_map(|(a, rest)| match rest {
                Some((mid, b)) => format!("{a}{mid}{b}"),
                None => a,
            })
    }

    /// A word from `pattern` that is no credential's name and holds none of
    /// the parts that make one, [`MORE_PARTS`] included: a line with it
    /// holds no second name.
    fn a_free_word(pattern: &'static str) -> impl Strategy<Value = String> {
        pattern.prop_filter("a credential's name", |w| {
            !CREDENTIAL_NAMES.contains(&w.as_str())
                && !CREDENTIAL_PARTS
                    .iter()
                    .chain(MORE_PARTS)
                    .any(|p| w.contains(p))
        })
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(2048))]

        /// Generated lines of one family: what should be hidden is.
        #[test]
        fn a_credential_value_hides_in_generated_form_1(
            lead in proptest::sample::select(vec!["", "x ", "[", "\"", "{\"", "a\u{1b}[0m"]),
            name in a_name(),
            before in proptest::collection::vec(filler(), 0..3),
            part in apart(),
            after in proptest::collection::vec(proptest::prop_oneof![filler(), apart()], 0..3),
            value in a_value(),
            tail in proptest::sample::select(vec!["", " ok", "\" ok", "\n"]),
        ) {
            let line = format!("{lead}{name}{}{part}{}{value}{tail}", before.concat(), after.concat());
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }

        /// Generated lines of one family: what should be hidden is.
        #[test]
        fn a_credential_value_hides_in_generated_form_3(
            name in a_name(),
            part in apart(),
            marks in proptest::collection::vec(
                (proptest::sample::select(vec![';', ',', '&', '{', '(', ')', ']', '}', '=', ':']), proptest::collection::vec(0usize..9, 1..3))
                    .prop_map(|(c, hows)| written_over(c, &hows)),
                1..4,
            ),
            space in proptest::sample::select(vec!["", " "]),
            value in a_value(),
        ) {
            let line = format!("x {name}{part}{}{space}{value} ok", marks.concat());
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }

        /// Generated lines of one family: what should be hidden is.
        #[test]
        fn a_credential_value_hides_in_generated_form_4(
            plain_name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            name in a_name(),
            sep in proptest::sample::select(vec!["=", ":", ": ", " = "]),
            twice in proptest::sample::select(vec!["=:", ":=", "==", "::", "= =", ": :", "=: ", ":= ", "=:=: "]),
            end in proptest::sample::select(vec!["&", ";", ","]),
            how in proptest::collection::vec(0usize..9, 1..3),
            opening in proptest::sample::select(vec!["\u{1b}]", "\\x1b]", "&#27;]", "\\e]"]),
            value in a_value(),
            plain_value in "Zq[A-Za-z0-9]{3,10}",
            part in apart(),
            form in 0usize..8,
        ) {
            let line = match form {
                0 => format!("x {name}{sep}{plain_value} ok"),
                1 => format!("x {plain_name}{twice}{plain_value} ok"),
                2 => format!("x {plain_name}{sep}{end}{plain_value} ok"),
                3 => format!("x {plain_name}{}{plain_value} ok", written_over('\\', &how)),
                4 => format!("x {plain_name}{opening}{sep}{plain_value} ok"),
                5 => format!("x {plain_name}{sep}{value} ok"),
                // An unusual form straight before the name.
                6 => format!("x {}{plain_name}{part}{plain_value} ok", written_over('\\', &how)),
                // An unusual form straight before the value, and a `;` after it.
                _ => format!("x {plain_name}{sep}{}{plain_value}; ok", written_over('&', &how)),
            };
            // A name with nothing inside it, or a value with nothing
            // inside it, is the plain form.
            proptest::prop_assume!(form != 0 || name.bytes().any(|c| !c.is_ascii_alphanumeric() && c != b'_' && c != b'-'));
            proptest::prop_assume!(
                form != 5 || value.bytes().any(|c| !c.is_ascii_alphanumeric() && !b",;&!?#".contains(&c))
            );
            // Only before a name that could start with such a form.
            proptest::prop_assume!(form != 6 || plain_name.starts_with(['t', 'n', 'r', 'e', 'a', 'b', 'f', 'v']));
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }

        /// A credential's name in code, a call or a block after it, with
        /// what follows a separator of its own, reads as it did.
        #[test]
        fn a_credential_name_in_code_reads_as_before(
            name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            open in proptest::sample::select(vec!["(", "{", " (", " {"]),
            word in a_free_word("([a-z]{1,8})?"),
            sep in proptest::sample::select(vec![": ", ":", " = ", ":?", ":.", ":#"]),
            other in "[a-z]{1,8}",
        ) {
            let close = if open.ends_with('(') { ")" } else { "}" };
            let line = format!("x {name}{open}{word}{sep}{other}{close} done");
            proptest::prop_assert_eq!(scrub_text(&line), scrub_text_before(&line), "{:?}", line);
        }

        /// Generated lines of one family: what should be hidden is.
        #[test]
        fn a_credential_value_hides_in_generated_form_5(
            name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            sep in proptest::sample::select(vec!["=", ":", ": ", " = "]),
            close in proptest::sample::select(vec![")", "]", "}", "))", "]}"]),
            space in proptest::sample::select(vec!["", " "]),
            value in "Zq[A-Za-z0-9]{0,10}",
            tail in proptest::sample::select(vec!["", " ok"]),
        ) {
            let line = format!("x {name}{sep}{close}{space}{value}{tail}");
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }

        /// Generated lines of one family: what should be hidden is.
        #[test]
        fn a_credential_value_hides_in_generated_form_2(
            name in a_name(),
            part in apart(),
            fill in proptest::collection::vec(filler(), 20..120),
            value in a_value(),
        ) {
            let line = format!("x {name}{part}{}{value} ok", fill.concat());
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }

        /// A credential's name followed by words, with nothing that sets a
        /// value apart, reads as it did.
        #[test]
        fn words_after_a_credential_name_read_as_before(
            name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            between in proptest::collection::vec(
                proptest::sample::select(vec![" ", "  ", "\t", "[", "]", "-", "|", ".", "*", "#", "~", "!", "?", "/"]),
                1..4,
            ),
            word in "[a-z]{1,8}( [a-z]{1,8})?",
            tail in proptest::sample::select(vec!["", " ok", ", more", ") (x)"]),
        ) {
            let line = format!("x {name}{}{word}{tail}", between.concat());
            proptest::prop_assert_eq!(scrub_text(&line), scrub_text_before(&line), "{:?}", line);
        }

        /// The reading by names only adds to what is hidden.
        #[test]
        fn a_line_hides_no_less_than_before(
            parts in proptest::collection::vec(
                proptest::prop_oneof![a_name(), apart(), filler(), a_value(), "[a-z ]{1,6}".prop_map(String::from)],
                1..10,
            ),
        ) {
            let line = parts.concat();
            let word = |s: &str| -> std::collections::BTreeSet<String> {
                s.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .filter(|w| !w.is_empty() && *w != "redacted" && *w != "hidden")
                    .map(String::from)
                    .collect()
            };
            let (now, was) = (scrub_text(&line), scrub_text_before(&line));
            proptest::prop_assert!(word(&now).is_subset(&word(&was)), "{:?}: {:?} against {:?}", line, now, was);
        }

        /// Generated lines of one family: what should be hidden is.
        #[test]
        fn a_credential_value_hides_in_generated_form_6(
            host in "[a-z]{2,8}\\.(example|test)",
            secret in "[A-Za-z]{0,20}[0-9][A-Za-z0-9_-]{15,30}",
            word in "[a-z]{3,15}",
            end in proptest::sample::select(vec!["/announce", "/scrape", "/ANNOUNCE", "/announce?info_hash=x"]),
            lead in proptest::sample::select(vec!["", "tracker ", "host="]),
        ) {
            let line = format!("{lead}{host}/{secret}{end} ok");
            let s = scrub_text(&line);
            proptest::prop_assert!(!s.contains(&secret), "{:?} -> {:?}", line, s);
            let line = format!("{lead}{host}/{word}{end} ok");
            proptest::prop_assert!(scrub_text(&line).contains(&word), "{:?}", line);
        }

        /// Generated lines of one family: what should be hidden is.
        #[test]
        fn a_credential_value_hides_in_generated_form_7(
            before in "[a-z_]{0,4}",
            part in proptest::sample::select(vec!["clearance", "csrf", "xsrf"]),
            after in "[a-z_]{0,4}",
            value in "Zq[A-Za-z0-9]{6,20}",
            form in 0usize..4,
        ) {
            let name = format!("{before}{part}{after}");
            let line = match form {
                0 => format!("x {name}={value} ok"),
                1 => format!("{{\"{name}\":\"{value}\"}}"),
                2 => format!("{name}={value}; next"),
                _ => format!("x {name}: {value}"),
            };
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(512))]

        /// Generated lines of one family: what should be hidden is.
        #[test]
        fn a_credential_value_hides_in_generated_form_8(
            name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            long in 130usize..1200,
            pick in 0usize..9,
            split in proptest::bool::ANY,
            sep in proptest::sample::select(vec!["=", ": ", " = ", "=>", " ", ""]),
            value in "Zq[A-Za-z0-9]{4,12}",
        ) {
            let run = match pick {
                0 => format!("\u{1b}[{}m", "1;".repeat(long / 2)),
                1 => format!("\u{1b}]8;;https://h.example/{}\u{7}", "a".repeat(long)),
                2 => format!("\u{1b}]8;;https://h.example/{}\u{1b}\\", "a".repeat(long)),
                3 => format!("\u{9b}{}m", "0;".repeat(long / 2)),
                4 => format!("\u{1b}[{}m", ";".repeat(long)),
                5 => format!("\u{1b}[?{}h", "?".repeat(long)),
                6 => format!("\u{9d}8;;https://h.example/{}\u{9c}", "a".repeat(long)),
                7 => format!("\u{90}q{}\u{9c}", "1".repeat(long)),
                // An opening with no end at all.
                _ => "\u{1b}]".to_string(),
            };
            // A name split by the run has a separator after it; one whole
            // may have the run itself as its separator.
            let line = match split && name.len() > 2 && sep.trim().len() == sep.len() && !sep.is_empty() {
                true => format!("x {}{run}{}{sep}{value} ok", &name[..1], &name[1..]),
                false => format!("x {name}{run}{sep}{value} ok"),
            };
            let s = scrub_text(&line);
            proptest::prop_assert!(zq_words(&s).is_empty(), "{:?} -> {:?}", line, s);
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(1024))]

        /// Generated lines of one family: a line hides no less than before.
        #[test]
        fn a_credential_value_hides_in_generated_form_9(
            part in proptest::sample::select(MORE_PARTS.to_vec()),
            upper in proptest::bool::ANY,
            lead in "[a-z_]{0,3}",
            sep in proptest::sample::select(vec!["=", ":", ": ", " = "]),
            filler in proptest::collection::vec(
                proptest::sample::select(vec!["\\", "\\\\", "\u{1b}", "&amp;", "&", " ", "\u{200b}"]),
                0..4,
            ),
            name in proptest::sample::select([CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat()),
            apart in apart(),
            around in proptest::sample::select(vec![("", ""), (" ", " "), ("", " "), (" ", "")]),
            value in "Zq[A-Za-z0-9]{3,10}",
        ) {
            let part = if upper { part.to_ascii_uppercase() } else { part.to_string() };
            let (a, b) = around;
            let line = format!("x {lead}{part}{sep}{}{name}{a}{apart}{b}{value} ok", filler.concat());
            let word = |s: &str| -> std::collections::BTreeSet<String> {
                s.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .filter(|w| !w.is_empty() && *w != "redacted" && *w != "hidden")
                    .map(String::from)
                    .collect()
            };
            let (now, was) = (scrub_text(&line), scrub_text_before(&line));
            proptest::prop_assert!(word(&now).is_subset(&word(&was)), "{:?}: {:?} against {:?}", line, now, was);
        }
    }

    /// Generated lines of one family: each of [`MORE_PARTS`] inside a longer
    /// name, and its value in each of ten forms. What should be hidden is.
    #[test]
    fn a_credential_value_hides_in_generated_form_10() {
        let alnum = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        let mut k = 0usize;
        for lead in 0..26 * 26 * 26 {
            let lead: String = [lead / 676, lead / 26 % 26, lead % 26]
                .iter()
                .map(|&c| char::from(b'a' + c as u8))
                .collect();
            for (part, form) in MORE_PARTS.iter().flat_map(|p| (0..10).map(move |f| (p, f))) {
                k += 1;
                let part = match k % 3 {
                    0 => part.to_ascii_uppercase(),
                    _ => part.to_string(),
                };
                let between = ["", "AbC9", "x_", "0"][k % 4];
                let after = ["", "_id", "-token", "_x", "s", "__"][k % 6];
                let name = format!("{lead}_{between}{part}{after}");
                let value: String = std::iter::once("Zq".to_string())
                    .chain(
                        (0..6 + k % 9)
                            .map(|j| char::from(alnum[(k * 31 + j * 7) % alnum.len()]).to_string()),
                    )
                    .collect();
                let line = match form {
                    0 => format!("x {name}={value} ok"),
                    1 => format!("{{\"{name}\":\"{value}\"}}"),
                    2 => format!("{name}={value}; next"),
                    3 => format!("x {name}: {value}"),
                    4 => format!("x {name} = '{value}' ok"),
                    5 => format!("x \"{name}\": \"{value}\", more"),
                    6 => format!("x {name}%3D{value} ok"),
                    7 => format!("x {name}: Some(\"{value}\")"),
                    8 => format!("x \"{name} \": \"{value}\""),
                    _ => format!("x {name}\"\": {value}"),
                };
                let s = scrub_text(&line);
                assert!(zq_words(&s).is_empty(), "{line:?} -> {s:?}");
            }
        }
    }

    /// Every three-letter word, in order.
    fn leads() -> impl Iterator<Item = String> {
        (0..26 * 26 * 26).map(|n: usize| {
            [n / 676, n / 26 % 26, n % 26]
                .iter()
                .map(|&c| char::from(b'a' + c as u8))
                .collect()
        })
    }

    /// The value forms of [`a_credential_value_hides_in_generated_form_10`].
    fn value_form(form: usize, name: &str, value: &str) -> String {
        match form % 10 {
            0 => format!("x {name}={value} ok"),
            1 => format!("{{\"{name}\":\"{value}\"}}"),
            2 => format!("{name}={value}; next"),
            3 => format!("x {name}: {value}"),
            4 => format!("x {name} = '{value}' ok"),
            5 => format!("x \"{name}\": \"{value}\", more"),
            6 => format!("x {name}%3D{value} ok"),
            7 => format!("x {name}: Some(\"{value}\")"),
            8 => format!("x \"{name} \": \"{value}\""),
            _ => format!("x {name}\"\": {value}"),
        }
    }

    /// Generated lines of one family: each credential name and part as one
    /// part of a longer name, between `_` and `-`, after one of a few
    /// contexts, and its value in each of ten forms. Where the name is a
    /// credential's, its value is hidden.
    #[test]
    fn a_credential_value_hides_in_generated_form_11() {
        let alnum = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        let names: Vec<&str> = [CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat();
        let mut k = 0usize;
        for lead in leads() {
            for part in &names {
                k += 1;
                let part = match k % 3 {
                    0 => part.to_ascii_uppercase(),
                    _ => part.to_string(),
                };
                let before = ["", "AbC9_", "x-", "0_"][k % 4];
                let after = ["", "_id", "-x", "_"][k / 4 % 4];
                let name = format!("{lead}_{before}{part}{after}");
                let value: String = std::iter::once("Zq".to_string())
                    .chain(
                        (0..6 + k % 9)
                            .map(|j| char::from(alnum[(k * 31 + j * 7) % alnum.len()]).to_string()),
                    )
                    .collect();
                if lead == "lsk" || lead == "lsf" {
                    assert!(tagged_name(&name), "{name:?}");
                }
                if !credential(&name) && !tagged_name(&name) {
                    continue;
                }
                let context = ["", "a\\n", "a%20", "\\t", "a\\x20", "a&#32;"][k / 16 % 6];
                let line = value_form(k, &format!("{context}{name}"), &value);
                let s = scrub_text(&line);
                assert!(zq_words(&s).is_empty(), "{line:?} -> {s:?}");
            }
        }
    }

    /// Generated lines of one family, each with a long generated word: the
    /// line reads as it does without the pass of [`with_tagged_names`].
    #[test]
    fn generated_long_words_keep_the_next_word() {
        let b64 = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut k = 0usize;
        for lead in leads() {
            k += 1;
            let part = CREDENTIAL_PARTS[k % CREDENTIAL_PARTS.len()];
            let public: String = (0..8)
                .map(|j| char::from(b64[(k * 13 + j * 5) % 62]))
                .collect();
            let mut secret: String = (0..43)
                .map(|j| char::from(b64[(k * 17 + j * 11) % 64]))
                .collect();
            let at = k % (43 - part.len() - 2);
            secret.replace_range(at..at + part.len() + 2, &format!("-{part}_"));
            let word = format!("{lead}_{public}_{secret}");
            assert_eq!(word.len(), 56);
            let line = value_form(k, &word, "Zqnext9");
            assert_eq!(
                with_tagged_names(|| scrub_text_before(&line)),
                scrub_text_before(&line),
                "{line:?}"
            );
        }
    }

    /// Generated lines of one family: the line reads as it does without the
    /// pass of [`with_tagged_names`].
    #[test]
    fn generated_words_read_as_before_when_no_part_matches() {
        let names: Vec<&str> = [CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat();
        let mut k = 0usize;
        for lead in leads() {
            k += 1;
            let inner = names[k % names.len()];
            let part = [
                format!("x{inner}"),
                format!("{inner}9"),
                "AbCd".to_string(),
                format!("Q{inner}Q"),
            ][k % 4]
                .clone();
            let after = ["", "_id", "-x", "_"][k / 4 % 4];
            let word = format!("{lead}_{part}{after}");
            let line = value_form(k, &word, "Zqnext9");
            assert_eq!(
                with_tagged_names(|| scrub_text_before(&line)),
                scrub_text_before(&line),
                "{line:?}"
            );
        }
    }

    /// Generated lines of one family, read by the first reading alone: with
    /// the pass of [`with_tagged_names`], a line whose name is one there
    /// hides its value where the same line with an ordinary credential's
    /// name does.
    #[test]
    fn generated_lines_hide_alike_in_the_first_reading() {
        let names: Vec<&str> = [CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat();
        let mut k = 0usize;
        for lead in leads() {
            for part in &names {
                k += 1;
                let before = ["", "AbC9_", "x-", "0_"][k % 4];
                let after = ["", "_id", "-x", "_"][k / 4 % 4];
                let name = format!("{lead}_{before}{part}{after}");
                if !tagged_name(&name) {
                    continue;
                }
                let line = value_form(k, &name, "Zqvalue9");
                let other = value_form(k, &format!("zzz_{before}token{after}"), "Zqvalue9");
                let hidden = zq_words(&with_tagged_names(|| scrub_text_floor(&line))).is_empty();
                let expected = zq_words(&scrub_text_floor(&other)).is_empty();
                assert_eq!(hidden, expected, "{line:?}");
            }
        }
    }

    /// Generated lines of one family, each with an escape inside its name:
    /// where the name is a credential's once the escape is read, its value
    /// is hidden.
    #[test]
    fn a_credential_value_hides_in_generated_form_12() {
        let mut k = 0usize;
        for lead in leads() {
            for part in CREDENTIAL_PARTS {
                k += 1;
                // The part's second letter, escaped.
                let c = part.as_bytes()[1];
                let escaped = match k % 3 {
                    0 => format!("%{c:02X}"),
                    1 => format!("&#{c};"),
                    _ => format!("\\x{c:02x}"),
                };
                let before = ["", "ab_", "x-"][k / 3 % 3];
                let name = format!("{lead}_{before}{}{escaped}{}", &part[..1], &part[2..]);
                let plain_name = format!("{lead}_{before}{part}");
                if !credential(&plain_name) && !tagged_name(&plain_name) {
                    continue;
                }
                let line = format!("x {name}=Zqvalue{k} ok");
                let s = scrub_text(&line);
                assert!(zq_words(&s).is_empty(), "{line:?} -> {s:?}");
            }
        }
    }

    /// Units built from the generators' parts, some with no letter or digit
    /// at all.
    fn generated_units(seed: u64, count: usize, letterless: bool) -> Vec<String> {
        let mut x = seed | 1;
        let mut next = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        let names: Vec<&str> = [CREDENTIAL_NAMES, CREDENTIAL_PARTS].concat();
        let mut parts: Vec<String> = Vec::new();
        for v in (1u32..32).filter(|v| !matches!(v, 9 | 10 | 13)) {
            parts.extend(char::from_u32(v).map(String::from));
        }
        for v in (0x2190u32..0x21a0)
            .chain(0x200bu32..0x2010)
            .chain([0xfeff, 0x2212, 0xff1d])
        {
            parts.extend(char::from_u32(v).map(String::from));
        }
        for c in [
            '=', ':', '>', ' ', '_', '-', ';', ',', '&', '{', '}', '"', '\\',
        ] {
            parts.push(c.to_string());
            parts.push(written(c, c as usize));
        }
        parts.extend(
            [
                "\u{1b}[", "\u{1b}]", "\u{9b}", "\u{1b}", "\u{9d}", "%1b]", "%c2%9b", "\\x1b]",
            ]
            .map(String::from),
        );
        (0..count)
            .map(|_| {
                let mut unit = String::new();
                if !letterless {
                    unit.push_str(names[next(names.len())]);
                }
                for _ in 0..1 + next(4) {
                    unit.push_str(&parts[next(parts.len())]);
                }
                if !letterless && next(2) == 0 {
                    unit.push('a');
                }
                unit
            })
            .collect()
    }

    /// The reading by names looks at each place of a generated line a
    /// bounded number of times, however its parts repeat.
    #[test]
    fn the_reading_by_names_does_bounded_work_per_byte() {
        let mut units = generated_units(0xbeef, 12, true);
        units.extend(generated_units(0xcafe, 12, false));
        for p in ["_", "-", "pw"] {
            for c in ["\u{1}", "\u{7}", "\u{7f}"] {
                units.push(format!("{p}{c}"));
                units.push(format!(
                    "{p}{}{}",
                    format!("{c}_").repeat(30),
                    c.repeat(200)
                ));
            }
        }
        for unit in units {
            let line = unit.repeat((16 << 10) / unit.len() + 1);
            named::STEPS.with(|s| s.set(0));
            let _ = named::cut(&line);
            let steps = named::STEPS.with(|s| s.get());
            assert!(
                steps <= 16 * line.len(),
                "{unit:?}: {steps} steps for {} bytes",
                line.len()
            );
        }
    }

    #[test]
    fn scrub_text_is_linear_over_generated_units() {
        let mut units = generated_units(0x5eed, 4, false);
        units.extend(generated_units(0xfeed, 4, true));
        // A name, then one part many times over.
        units.extend(generated_units(0xd00d, 2, false).into_iter().map(|u| {
            let tail = u.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
            let name = &u[..u.len() - tail.len()];
            format!("{name}{}", tail.repeat(20))
        }));
        for unit in &units {
            assert_linear(unit, 4 << 10, 16);
        }
        // After a name and an opening, a part over and over; and one large
        // case.
        let opening = generated_units(0x0be7, 1, false).remove(0);
        let part = generated_units(0x9a27, 1, true).remove(0);
        assert_linear_after(&opening, &part, 4 << 10, 16);
        assert_linear(&units[0], 64 << 10, 16);
    }
}
