//! The §12.1 data kinds in a companion's output. A companion's lines are
//! untyped text, so the torrent names, file paths, URLs and search
//! queries they may carry are found by their shape:
//!
//! - **Quoted text** (`"…"`, `'…'`, `` `…` ``, `“…”`, `‘…’`, `«…»`, `„…“`)
//!   is a name or a query. Its quotes stay and its text becomes
//!   `[hidden]`. A quoted key (`"key":`) stays, so a JSON line keeps its
//!   shape; a quote never closed hides the rest of the line.
//! - **A URL** (`scheme://…`, `magnet:…`) is hidden whole, up to the next
//!   space or quote.
//! - **A path** that starts a word (`/…`, `~/…`, `C:\…`, `C:/…`, `\\…`) is
//!   hidden up to the next space, quote or list punctuation.
//!
//! The ring keeps this form of every line, and the plain one only while
//! the live log shows every one of these kinds ([`live_shows_all`]).

use lodestar_log::{Kind, Output};

/// What hidden text becomes, as in Lodestar's own lines.
pub use lodestar_log::HIDDEN;

/// The kinds a companion's line may carry, as far as its shape tells.
pub const KINDS: [Kind; 4] = [Kind::Name, Kind::Path, Kind::Url, Kind::Query];

/// Whether the live log shows every kind in [`KINDS`] now. No runtime
/// status (tests, tools) is the Private preset: it doesn't.
pub fn live_shows_all() -> bool {
    let Some(status) = lodestar_log::status() else {
        return false;
    };
    KINDS.iter().all(|kind| {
        status
            .kinds
            .iter()
            .any(|k| k.kind == *kind && k.outputs.get(Output::Live as usize) == Some(&true))
    })
}

/// `line` with every quoted text, URL and path in it hidden.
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
                    if end > open && !is_key(&line[after..]) {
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
        let token = start.then(|| url_len(rest).or_else(|| path_len(rest)));
        if let Some(len) = token.flatten() {
            out.push_str(HIDDEN);
            i += len;
            continue;
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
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

/// Whether what follows a closing quote makes the quoted text a key.
fn is_key(after: &str) -> bool {
    after.trim_start_matches([' ', '\t']).starts_with(':')
}

/// Ends a URL or a path.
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

/// The length of a path at the start of `s`.
fn path_len(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let next_is_name = |at: usize| {
        s[at..]
            .chars()
            .next()
            .is_some_and(|c| !ends_token(c) && !matches!(c, '/' | '\\'))
    };
    let path = match b {
        [b'/', ..] => next_is_name(1),
        [b'~', b'/', ..] => next_is_name(2),
        [b'\\', b'\\', ..] => next_is_name(2),
        [d, b':', b'\\' | b'/', ..] if d.is_ascii_alphabetic() => true,
        _ => false,
    };
    path.then(|| {
        token_len(s, |c| {
            ends_token(c) || matches!(c, ',' | ';' | ')' | ']' | '}')
        })
    })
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
        assert_eq!(hide(r#"added "x y z" ok"#), r#"added "[hidden]" ok"#);
        assert_eq!(hide("saved 'x y' ok"), "saved '[hidden]' ok");
        assert_eq!(hide("get http://h/p?q ok"), "get [hidden] ok");
        assert_eq!(hide("at /a/b c"), "at [hidden] c");
        assert_eq!(hide(r"at C:\a\b, c"), "at [hidden], c");
        assert_eq!(hide(r"at \\srv\share c"), "at [hidden] c");
        assert_eq!(hide("open magnet:?xt=1 ok"), "open [hidden] ok");
    }

    #[test]
    fn keys_words_and_arithmetic_stay() {
        assert_eq!(
            hide(r#"{"state": "x", "n": 1}"#),
            r#"{"state": "[hidden]", "n": 1}"#
        );
        assert_eq!(hide("it's a/b 1 / 2 ok"), "it's a/b 1 / 2 ok");
        assert_eq!(hide(r#"empty "" ok"#), r#"empty "" ok"#);
    }

    #[test]
    fn an_unclosed_quote_hides_the_rest_of_the_line() {
        assert_eq!(hide(r#"name "x y"#), r#"name "[hidden]"#);
        assert_eq!(hide("name “x"), "name “[hidden]");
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
        "[A-Za-z0-9][A-Za-z0-9 ._-]{0,20}[A-Za-z0-9]".prop_map(|w| format!("Qz{w}Qz"))
    }

    proptest! {
        #[test]
        fn hide_never_panics(text in "\\PC{0,120}") {
            let _ = hide(&text);
        }

        #[test]
        fn a_quoted_name_never_shows(
            before in "[a-z :=,]{0,20}",
            name in word(),
            after in "[a-z ,.;]{0,20}",
            q in 0usize..6,
        ) {
            let (o, c) = [("\"", "\""), ("'", "'"), ("`", "`"), ("“", "”"), ("«", "»"), ("„", "“")][q];
            let line = format!("{before} {o}{name}{c} {after}");
            prop_assert!(!hide(&line).contains("Qz"), "{line}");
        }

        #[test]
        fn a_path_or_url_never_shows(
            before in "[a-z :=]{0,20}",
            name in "[A-Za-z0-9._-]{1,20}",
            after in "[a-z ]{0,20}",
            shape in 0usize..7,
        ) {
            let token = match shape {
                0 => format!("/data/Qz{name}"),
                1 => format!("~/Qz{name}"),
                2 => format!("D:\\x\\Qz{name}"),
                3 => format!("D:/Qz{name}"),
                4 => format!("\\\\host\\Qz{name}"),
                5 => format!("https://h.example/Qz{name}"),
                _ => format!("magnet:?dn=Qz{name}"),
            };
            let line = format!("{before} {token} {after}");
            prop_assert!(!hide(&line).contains("Qz"), "{line}");
        }
    }
}
