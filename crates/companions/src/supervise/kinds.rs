//! The §12.1 data kinds in a companion's output. A companion's lines are
//! untyped text, so the torrent names, file paths, URLs and search
//! queries they may carry are found by their shape. Each rule errs
//! towards hiding:
//!
//! - **Quoted text** (`"…"`, `'…'`, `` `…` ``, `“…”`, `‘…’`, `«…»`, `„…“`)
//!   is a name or a query. Its quotes stay and its text becomes
//!   `[hidden]`. A quoted key stays (`"key":` after `{` or `,`), so a JSON
//!   line keeps its shape; a quote never closed hides the rest of the
//!   line.
//! - **Bracketed text** (`[…]`) is hidden too, unless it's a log level, a
//!   number or time, or a mark an earlier stage left (`[redacted]`). An
//!   unclosed bracket hides the rest of the line.
//! - **A word that names what follows** (`added`, `saving`, `completed`,
//!   `torrent`, `search` and the like: [`NAMING`]) hides the rest of the
//!   line after it.
//! - **A URL** (`scheme://…`, `magnet:…`) is hidden whole, up to the next
//!   space or quote.
//! - **A path**, absolute (`/…`, `~/…`, `C:\…`, `C:/…`, `\\…`) or relative
//!   (a word with a slash between two names), hides the rest of the
//!   line: a path's names may hold spaces.
//!
//! The ring keeps this form of every line, and the plain one only while
//! the live log shows every one of these kinds ([`live_shows_all`]).

use lodestar_log::{Kind, Output};

/// What hidden text becomes, as in Lodestar's own lines.
pub use lodestar_log::HIDDEN;

/// The kinds a companion's line may carry, as far as its shape tells.
pub const KINDS: [Kind; 4] = [Kind::Name, Kind::Path, Kind::Url, Kind::Query];

/// Words after which a line names a torrent, a file or a search: the rest
/// of the line is hidden. Compared without case, as whole words.
pub const NAMING: &[&str] = &[
    "add",
    "added",
    "adding",
    "category",
    "check",
    "checking",
    "complete",
    "completed",
    "delete",
    "deleted",
    "deleting",
    "download",
    "downloaded",
    "downloading",
    "file",
    "filename",
    "files",
    "finished",
    "folder",
    "grab",
    "grabbed",
    "grabbing",
    "import",
    "imported",
    "importing",
    "move",
    "moved",
    "moving",
    "name",
    "pause",
    "paused",
    "query",
    "release",
    "releases",
    "remove",
    "removed",
    "removing",
    "rename",
    "renamed",
    "resume",
    "resumed",
    "save",
    "saved",
    "saving",
    "search",
    "searching",
    "seeding",
    "term",
    "terms",
    "title",
    "torrent",
    "torrents",
];

/// Bracketed words that stay: log levels and the marks earlier stages
/// leave. Compared without case.
const KEPT_BRACKETS: &[&str] = &[
    "crit",
    "critical",
    "cut",
    "dbg",
    "debug",
    "err",
    "error",
    "fatal",
    "hidden",
    "inf",
    "info",
    "information",
    "notice",
    "redacted",
    "trace",
    "verbose",
    "warn",
    "warning",
    "wrn",
];

/// Whether the live log shows every kind in [`KINDS`] now. No runtime
/// status (tests, tools) is the Private preset: it doesn't. A kind whose
/// time has run out doesn't show, even before the runtime applies the
/// switch.
pub fn live_shows_all() -> bool {
    let Some(status) = lodestar_log::status() else {
        return false;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(i64::MAX, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    KINDS.iter().all(|kind| {
        status.kinds.iter().any(|k| {
            k.kind == *kind
                && k.outputs.get(Output::Live as usize) == Some(&true)
                && (k.until == -1 || k.until > now)
        })
    })
}

/// `line` with every name, path, URL and query its shape shows hidden.
pub fn hide(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < line.len() {
        let rest = &line[i..];
        let Some(c) = rest.chars().next() else { break };
        let start = word_start(line, i);
        if let Some(close) = closing_quote(c, start) {
            let open = i + c.len_utf8();
            match find_close(line, open, close) {
                Some(end) => {
                    let after = end + close.len_utf8();
                    out.push(c);
                    if end > open && !is_key(&line[..i], &line[after..]) {
                        out.push_str(HIDDEN);
                    } else {
                        out.push_str(&line[open..end]);
                    }
                    out.push(close);
                    i = after;
                }
                None => {
                    out.push(c);
                    if open < line.len() {
                        out.push_str(HIDDEN);
                    }
                    i = line.len();
                }
            }
            continue;
        }
        if c == '[' {
            i += bracket(rest, &mut out);
            continue;
        }
        if start {
            if let Some(len) = url_len(rest) {
                out.push_str(HIDDEN);
                i += len;
                continue;
            }
            if let Some(len) = naming_word(rest) {
                out.push_str(&rest[..len]);
                hide_rest(&rest[len..], &mut out);
                break;
            }
            if is_path(rest) {
                out.push_str(HIDDEN);
                break;
            }
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Pushes what's left of a line after a naming word: its spaces and colons, then
/// `[hidden]` for anything else.
fn hide_rest(rest: &str, out: &mut String) {
    let kept = rest.len() - rest.trim_start_matches([' ', '\t', ':', '=']).len();
    out.push_str(&rest[..kept]);
    if kept < rest.len() {
        out.push_str(HIDDEN);
    }
}

/// The length of a naming word ([`NAMING`]) at the start of `s`.
fn naming_word(s: &str) -> Option<usize> {
    let len = s
        .char_indices()
        .find(|(_, c)| !c.is_ascii_alphabetic())
        .map_or(s.len(), |(at, _)| at);
    let word = &s[..len];
    let whole = s[len..].chars().next().is_none_or(|c| !c.is_alphanumeric());
    (len > 0 && whole && NAMING.iter().any(|n| n.eq_ignore_ascii_case(word))).then_some(len)
}

/// Pushes the bracketed text at the start of `s` (which starts with `[`),
/// hidden unless it's kept, and returns how much of `s` it took.
fn bracket(s: &str, out: &mut String) -> usize {
    let mut depth = 0usize;
    let mut close = None;
    for (at, c) in s.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(at);
                    break;
                }
            }
            _ => {}
        }
    }
    match close {
        Some(end) => {
            let inner = &s[1..end];
            if inner.is_empty() || kept_bracket(inner) {
                out.push_str(&s[..=end]);
            } else {
                out.push('[');
                out.push_str(HIDDEN);
                out.push(']');
            }
            end + 1
        }
        // What a terminal colour code leaves once its escape is cleaned.
        None if colour_code(&s[1..]) => {
            out.push('[');
            1
        }
        None => {
            out.push('[');
            if s.len() > 1 {
                out.push_str(HIDDEN);
            }
            s.len()
        }
    }
}

/// Whether bracketed text stays: a log level or mark, or a number or time.
fn kept_bracket(inner: &str) -> bool {
    let word = inner.trim();
    KEPT_BRACKETS.iter().any(|k| k.eq_ignore_ascii_case(word))
        || (word.bytes().any(|b| b.is_ascii_digit())
            && word
                .bytes()
                .all(|b| b.is_ascii_digit() || b" :.,-/+TZ".contains(&b)))
}

/// Whether `s` (after a `[`) starts like a terminal control code: digits
/// and `;`, then one letter that ends the word.
fn colour_code(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = b
        .iter()
        .take_while(|b| b.is_ascii_digit() || **b == b';')
        .count();
    let letter = b.get(digits).is_some_and(u8::is_ascii_alphabetic);
    let ends = b.get(digits + 1).is_none_or(|n| !n.is_ascii_alphabetic());
    letter && (digits > 0 || ends)
}

/// Whether the character at `i` starts a word: the line's start, or after
/// a character that can't be part of a word, a path or a URL.
fn word_start(line: &str, i: usize) -> bool {
    match line[..i].chars().next_back() {
        None => true,
        Some(p) => !(p.is_alphanumeric() || matches!(p, '/' | '\\' | '.' | '-' | '_' | '~' | '+')),
    }
}

/// The quote that closes `c`, if `c` opens one here. An apostrophe opens
/// only at a word's start, so `it's` is a word, not a quote.
fn closing_quote(c: char, start: bool) -> Option<char> {
    match c {
        '"' => Some('"'),
        '`' => Some('`'),
        '“' => Some('”'),
        '«' => Some('»'),
        '„' => Some('“'),
        '\'' if start => Some('\''),
        '‘' if start => Some('’'),
        _ => None,
    }
}

/// Where `close` closes a quote opened before `from`: a backslash escapes
/// the next character, and an apostrophe closes only at a word's end.
fn find_close(line: &str, from: usize, close: char) -> Option<usize> {
    let mut chars = line[from..].char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c == '\\' {
            chars.next();
            continue;
        }
        if c != close {
            continue;
        }
        let word_end = chars.peek().is_none_or(|(_, n)| !n.is_alphanumeric());
        if matches!(close, '\'' | '’') && !word_end {
            continue;
        }
        return Some(from + at);
    }
    None
}

/// Whether the quoted text between `before` and `after` is a key: a
/// colon follows it, and it follows `{` or `,`.
fn is_key(before: &str, after: &str) -> bool {
    let opens = before
        .trim_end_matches([' ', '\t'])
        .chars()
        .next_back()
        .is_some_and(|c| matches!(c, '{' | ','));
    opens && after.trim_start_matches([' ', '\t']).starts_with(':')
}

/// Ends a URL or a word.
fn ends_token(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '“' | '”' | '«' | '»')
}

/// The length of a URL at the start of `s`: `scheme://…` or `magnet:…`.
fn url_len(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let scheme = b
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-'))
        .count();
    let url = scheme > 0
        && b[0].is_ascii_alphabetic()
        && (s[scheme..].starts_with("://")
            || (s[..scheme].eq_ignore_ascii_case("magnet") && s[scheme..].starts_with(':')));
    url.then(|| token_len(s, ends_token))
}

/// Whether a path starts `s`: an absolute one, or a word with a slash
/// between two names that isn't a fraction or a version (`1/2`,
/// `HTTP/1.1`).
fn is_path(s: &str) -> bool {
    let b = s.as_bytes();
    let next_is_name = |at: usize| {
        s[at..]
            .chars()
            .next()
            .is_some_and(|c| !ends_token(c) && !matches!(c, '/' | '\\'))
    };
    let absolute = match b {
        [b'/', ..] => next_is_name(1),
        [b'~', b'/', ..] => next_is_name(2),
        [b'\\', b'\\', ..] => next_is_name(2),
        [d, b':', b'\\' | b'/', ..] if d.is_ascii_alphabetic() => true,
        _ => false,
    };
    if absolute {
        return true;
    }
    let word = &s[..token_len(s, ends_token)];
    let mut parts = word.split(['/', '\\']).filter(|p| !p.is_empty());
    let first = parts.next();
    let later: Vec<&str> = parts.collect();
    first.is_some()
        && !later.is_empty()
        && word.contains(['/', '\\'])
        && !later
            .iter()
            .all(|p| p.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

/// The length of the run of `s` before the first character that `end`
/// accepts.
fn token_len(s: &str, end: impl Fn(char) -> bool) -> usize {
    s.char_indices()
        .find(|(_, c)| end(*c))
        .map_or(s.len(), |(at, _)| at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn quoted_text_urls_and_paths_are_hidden() {
        assert_eq!(hide(r#"got "x y z" ok"#), r#"got "[hidden]" ok"#);
        assert_eq!(hide("got 'x y' ok"), "got '[hidden]' ok");
        assert_eq!(hide("get http://h/p?q ok"), "get [hidden] ok");
        assert_eq!(hide("at /a/b c"), "at [hidden]");
        assert_eq!(hide(r"at C:\a b\c d, e"), "at [hidden]");
        assert_eq!(hide(r"at \\srv\share c"), "at [hidden]");
        assert_eq!(hide("open magnet:?xt=1 ok"), "open [hidden] ok");
    }

    #[test]
    fn relative_paths_are_hidden_but_fractions_and_versions_stay() {
        assert_eq!(hide("to data/x y/z.bin now"), "to [hidden]");
        assert_eq!(hide(r"to x\y z"), "to [hidden]");
        assert_eq!(hide("got 1/2 over HTTP/1.1 ok"), "got 1/2 over HTTP/1.1 ok");
    }

    #[test]
    fn bracketed_text_is_hidden_unless_a_level_number_or_mark() {
        assert_eq!(hide("[Info] x: [a b] y"), "[Info] x: [[hidden]] y");
        assert_eq!(
            hide("[2026-01-02 03:04:05] ok [1/3]"),
            "[2026-01-02 03:04:05] ok [1/3]"
        );
        assert_eq!(hide("k=[redacted] [hidden] []"), "k=[redacted] [hidden] []");
        assert_eq!(hide("x [a [b] c] y"), "x [[hidden]] y");
        assert_eq!(hide("x [open y"), "x [[hidden]");
        assert_eq!(hide(" [31mred [0m ok"), " [31mred [0m ok");
    }

    #[test]
    fn a_naming_word_hides_the_rest_of_the_line() {
        assert_eq!(hide("Added x y z"), "Added [hidden]");
        assert_eq!(hide("ok, SAVING: x"), "ok, SAVING: [hidden]");
        assert_eq!(hide("job completed"), "job completed");
        // Only the whole word.
        assert_eq!(hide("additional x y"), "additional x y");
    }

    #[test]
    fn keys_words_and_arithmetic_stay() {
        assert_eq!(
            hide(r#"{"state": "x", "n": 1}"#),
            r#"{"state": "[hidden]", "n": 1}"#
        );
        assert_eq!(hide("it's 1 / 2 ok"), "it's 1 / 2 ok");
        // A quoted text before a colon is a key only after `{` or `,`.
        assert_eq!(hide("failed 'x y': z"), "failed '[hidden]': z");
        assert_eq!(hide(r#""x y": z"#), r#""[hidden]": z"#);
        assert_eq!(hide(r#"empty "" ok"#), r#"empty "" ok"#);
    }

    #[test]
    fn an_unclosed_quote_hides_the_rest_of_the_line() {
        assert_eq!(hide(r#"got "x y"#), r#"got "[hidden]"#);
        assert_eq!(hide("got “x"), "got “[hidden]");
    }

    #[test]
    fn escaped_quotes_stay_inside() {
        assert_eq!(hide(r#"n "a \" b" ok"#), r#"n "[hidden]" ok"#);
    }

    #[test]
    fn without_a_runtime_the_live_log_is_private() {
        assert!(!live_shows_all());
    }

    /// A word that hiding must remove wherever it's put.
    fn word() -> impl Strategy<Value = String> {
        "[A-Za-z0-9][A-Za-z0-9 ._()-]{0,20}[A-Za-z0-9]".prop_map(|w| format!("Qz{w}Qz"))
    }

    /// Text around it, without a word that hiding acts on.
    fn plain() -> impl Strategy<Value = String> {
        "[a-z ,.;]{0,20}".prop_filter("no naming word", |t| {
            !t.split(|c: char| !c.is_ascii_alphabetic())
                .any(|w| NAMING.contains(&w))
        })
    }

    proptest! {
        #[test]
        fn hide_never_panics(text in "\\PC{0,120}") {
            let _ = hide(&text);
        }

        #[test]
        fn a_quoted_or_bracketed_name_never_shows(
            before in plain(),
            name in word(),
            after in plain(),
            q in 0usize..7,
        ) {
            let (o, c) = [
                ("\"", "\""), ("'", "'"), ("`", "`"), ("“", "”"), ("«", "»"), ("„", "“"),
                ("[", "]"),
            ][q];
            let line = format!("{before} {o}{name}{c} {after}");
            prop_assert!(!hide(&line).contains("Qz"), "{line}");
        }

        #[test]
        fn a_name_after_a_naming_word_never_shows(
            before in plain(),
            verb in prop::sample::select(NAMING.to_vec()),
            upper in any::<bool>(),
            sep in prop::sample::select(vec![" ", ": ", " = ", "\t"]),
            name in word(),
        ) {
            let verb = if upper { verb.to_uppercase() } else { verb.to_owned() };
            let line = format!("{before} {verb}{sep}{name}");
            prop_assert!(!hide(&line).contains("Qz"), "{line}");
        }

        #[test]
        fn a_path_or_url_never_shows(
            before in plain(),
            name in "[A-Za-z0-9._ -]{1,20}",
            after in plain(),
            shape in 0usize..9,
        ) {
            let token = match shape {
                0 => format!("/data/Qz{name}"),
                1 => format!("~/Qz{name}"),
                2 => format!("D:\\x\\Qz{name}"),
                3 => format!("D:/Qz{name}"),
                4 => format!("\\\\host\\Qz{name}"),
                5 => format!("data/Qz{name}"),
                6 => format!("x\\y\\Qz{name}"),
                7 => format!("https://h.example/Qz{}", name.replace(' ', "")),
                _ => format!("magnet:?dn=Qz{}", name.replace(' ', "")),
            };
            let line = format!("{before} {token} {after}");
            prop_assert!(!hide(&line).contains("Qz"), "{line}");
        }
    }
}
