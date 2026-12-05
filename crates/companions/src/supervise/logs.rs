//! A companion's output: a ring bounded in bytes, filled one line at a
//! time, with credentials redacted before a line enters it (plan Q7).
//!
//! - **Bounded.** [`RING_BYTES`] per companion, counting each line's bytes
//!   plus one for its newline; the oldest lines go first. A line is cut at
//!   [`LINE_BYTES`], so output without a newline can't grow without limit.
//! - **Redacted first.** A [`Lines`] assembler joins reads into whole lines
//!   before [`Redactor::redact`] sees them, so a secret split across two
//!   reads is still found. A long line's matches are found over a window
//!   [`MAX_SECRET`] bytes wider than the cut, and only raw text before the
//!   cut is kept, so a secret up to that long leaves no prefix at the cut.
//! - **Cleaned.** Characters that aren't printable text become spaces
//!   before anything else reads the line ([`clean`]).
//! - **Scrubbed.** After the known secrets and key names, each line goes
//!   through the same text scrubber as Lodestar's own lines
//!   ([`lodestar_log::url::scrub_text`]), under the logging rules (§12.1).
//! - **Data kinds.** Names, paths, URLs and queries are hidden as §12.1's
//!   switches say for the live log ([`kinds`](super::kinds)). The ring
//!   keeps the hidden form of every line, and the plain one only while the
//!   live log shows all four; a line is read back plain only while it
//!   still does.
//! - **Lossy.** Output that isn't UTF-8 is read lossily; nothing panics.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use lodestar_integrations::secret::Secret;
use zeroize::Zeroizing;

use super::kinds;

/// The ring's size per companion (plan Q7: 1 MB).
pub const RING_BYTES: usize = 1 << 20;
/// The longest line kept, in bytes; the rest of the line is dropped.
pub const LINE_BYTES: usize = 8 * 1024;
/// The longest secret [`Redactor`] guarantees to find at a line's cut.
/// Longer known secrets are still redacted wherever they're whole.
pub const MAX_SECRET: usize = 512;
/// What each line costs beyond its text, roughly a `String`'s and the
/// queue's own memory, so a flood of empty lines stays within the cap.
pub const LINE_OVERHEAD: usize = 32;
/// What a redacted value becomes.
pub const REDACTED: &str = "[redacted]";
/// Appended to a line that was cut.
const CUT: &str = " [cut]";
/// Known secrets shorter than this are matched only as whole tokens
/// (between bytes that can't be part of a word): anywhere, they would
/// redact parts of ordinary words.
const MIN_SECRET: usize = 6;

/// Keys whose value is redacted wherever it follows `=` or `:`
/// (matched without case; `-` and `_` are ignored inside a key).
const KEYS: &[&str] = &[
    "password",
    "passwd",
    "pass",
    "pwd",
    "apikey",
    "token",
    "accesstoken",
    "secret",
    "clientsecret",
    "sid",
    "session",
];
/// Keys whose whole remaining line is redacted (`Authorization: Basic …`,
/// every pair of a `Cookie:` header).
const LINE_KEYS: &[&str] = &[
    "authorization",
    "proxyauthorization",
    "xapikey",
    "cookie",
    "cookies",
    "setcookie",
];
/// Keys whose value is redacted only as a quoted key (`"value": …`):
/// unquoted, they're ordinary words.
const QUOTED_KEYS: &[&str] = &["value"];

/// Removes credentials from a line of a companion's output.
#[derive(Default)]
pub struct Redactor {
    secrets: Vec<Zeroizing<String>>,
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Redactor({} secrets)", self.secrets.len())
    }
}

impl Redactor {
    /// Redacts these secrets (the companion's generated and pasted
    /// credentials, CMP-3) as well as the common shapes.
    pub fn new<'a>(secrets: impl IntoIterator<Item = &'a Secret>) -> Redactor {
        let mut secrets: Vec<Zeroizing<String>> = secrets
            .into_iter()
            .map(|s| s.expose())
            .filter(|s| !s.is_empty())
            .map(|s| Zeroizing::new(s.to_owned()))
            .collect();
        secrets.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        secrets.dedup_by(|a, b| a.as_str() == b.as_str());
        Redactor { secrets }
    }

    /// The line with every known secret and every value after a known key
    /// replaced by [`REDACTED`].
    pub fn redact(&self, line: &str) -> String {
        self.redact_to(line, line.len())
    }

    /// The first `cut` bytes of `line`, redacted. Matches are found in the
    /// whole of `line`, so one that crosses the cut is still replaced and
    /// leaves no prefix; the result never holds text from past the cut.
    pub fn redact_to(&self, line: &str, cut: usize) -> String {
        let mut cut = cut.min(line.len());
        while !line.is_char_boundary(cut) {
            cut -= 1;
        }
        let mut out = String::with_capacity(cut);
        let mut copied = 0;
        for (start, end) in self.spans(line) {
            if start >= cut {
                break;
            }
            out.push_str(&line[copied..start]);
            out.push_str(REDACTED);
            copied = end;
        }
        if copied < cut {
            out.push_str(&line[copied..cut]);
        }
        out
    }

    /// Byte ranges to redact, sorted and merged.
    fn spans(&self, line: &str) -> Vec<(usize, usize)> {
        let b = line.as_bytes();
        let mut spans = key_spans(line);
        for s in &self.secrets {
            for (at, m) in line.match_indices(s.as_str()) {
                let end = at + m.len();
                let token = s.len() >= MIN_SECRET
                    || ((at == 0 || !key_byte(b[at - 1])) && (end == b.len() || !key_byte(b[end])));
                if token {
                    spans.push((at, end));
                }
            }
        }
        spans.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
        for (s, e) in spans {
            match merged.last_mut() {
                Some(last) if s <= last.1 => last.1 = last.1.max(e),
                _ => merged.push((s, e)),
            }
        }
        merged
    }
}

/// Past the quotes, spaces, tabs and zero-width joiners at `j`: what may
/// stand between a key, its `=` or `:`, and its value.
fn skip_gap(b: &[u8], mut j: usize) -> usize {
    const JOINERS: [&[u8]; 2] = ["\u{200C}".as_bytes(), "\u{200D}".as_bytes()];
    loop {
        if j < b.len() && matches!(b[j], b'"' | b'\'' | b' ' | b'\t') {
            j += 1;
        } else if let Some(n) = JOINERS.iter().find(|z| b[j..].starts_with(z)) {
            j += n.len();
        } else {
            return j;
        }
    }
}

/// Whether `b` ends a value after a key.
fn ends_value(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'&' | b'"' | b'\'' | b',' | b';' | b'}' | b'<' | b')')
}

/// Whether `b` may be part of a key name.
fn key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// The value after each key in [`KEYS`] and the rest of the line after
/// each key in [`LINE_KEYS`]. A key is a run of letters, digits, `-` and
/// `_` (compared without case, ignoring `-` and `_`), followed by optional
/// quotes and spaces, then `=` or `:`.
fn key_spans(line: &str) -> Vec<(usize, usize)> {
    let b = line.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if !key_byte(b[i]) || (i > 0 && key_byte(b[i - 1])) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && key_byte(b[i]) {
            i += 1;
        }
        let name: String = line[start..i]
            .bytes()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase() as char)
            .collect();
        let whole_line = LINE_KEYS.contains(&name.as_str());
        let quoted = start > 0 && matches!(b[start - 1], b'"' | b'\'');
        let key = KEYS.contains(&name.as_str()) || (quoted && QUOTED_KEYS.contains(&name.as_str()));
        if !whole_line && !key {
            continue;
        }
        let mut j = skip_gap(b, i);
        if j >= b.len() || !matches!(b[j], b'=' | b':') {
            continue;
        }
        j += 1;
        j = skip_gap(b, j);
        let end = if whole_line {
            b.len()
        } else {
            let mut k = j;
            while k < b.len() && !ends_value(b[k]) {
                k += 1;
            }
            k
        };
        if end > j {
            spans.push((j, end));
        }
        i = end.max(i);
    }
    spans
}

/// One line in the ring, redacted and cut.
struct Line {
    /// With the data kinds hidden: always kept.
    hidden: String,
    /// Without: kept only if the live log showed every kind when it came.
    full: Option<String>,
}

impl Line {
    /// What it costs against the ring's cap.
    fn cost(&self) -> usize {
        self.hidden.len() + self.full.as_ref().map_or(0, String::len) + LINE_OVERHEAD
    }
}

/// The ring itself: whole, redacted lines, oldest first.
struct Ring {
    lines: VecDeque<Line>,
    bytes: usize,
    cap: usize,
}

/// Whether the data kinds show now: [`kinds::live_shows_all`] in shipped
/// builds.
pub type Shows = Arc<dyn Fn() -> bool + Send + Sync>;

/// One companion's log ring, shared between its output readers and
/// whoever shows it. The lock is held only to push or copy lines, never
/// across an await.
#[derive(Clone)]
pub struct LogRing {
    ring: Arc<Mutex<Ring>>,
    shows: Shows,
}

// Never its lines.
impl std::fmt::Debug for LogRing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LogRing({} bytes)", self.bytes())
    }
}

impl Default for LogRing {
    fn default() -> LogRing {
        LogRing::with_capacity(RING_BYTES)
    }
}

impl LogRing {
    /// A ring holding at most `cap` bytes.
    pub fn with_capacity(cap: usize) -> LogRing {
        LogRing::with_shows(cap, Arc::new(kinds::live_shows_all))
    }

    /// A ring holding at most `cap` bytes, asking `shows` whether the data
    /// kinds show (tests).
    pub fn with_shows(cap: usize, shows: Shows) -> LogRing {
        LogRing {
            ring: Arc::new(Mutex::new(Ring {
                lines: VecDeque::new(),
                bytes: 0,
                cap,
            })),
            shows,
        }
    }

    fn ring(&self) -> std::sync::MutexGuard<'_, Ring> {
        self.ring.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds one line that has already been redacted and cut.
    fn push(&self, line: Line) {
        let mut ring = self.ring();
        let cost = line.cost();
        if cost > ring.cap {
            return;
        }
        while ring.bytes + cost > ring.cap {
            match ring.lines.pop_front() {
                Some(old) => ring.bytes -= old.cost(),
                None => break,
            }
        }
        ring.bytes += cost;
        ring.lines.push_back(line);
    }

    /// A copy of the lines, oldest first: each plain only if it was kept
    /// plain and the data kinds still show.
    pub fn lines(&self) -> Vec<String> {
        // Asked before the lock is taken, never under it: a line pushed in
        // between is read as the switches stood a moment earlier.
        let shows = (self.shows)();
        let ring = self.ring();
        ring.lines
            .iter()
            .map(|l| match (&l.full, shows) {
                (Some(full), true) => full.clone(),
                _ => l.hidden.clone(),
            })
            .collect()
    }

    /// The bytes the ring charges: each line's forms plus
    /// [`LINE_OVERHEAD`].
    pub fn bytes(&self) -> usize {
        self.ring().bytes
    }
}

/// Joins one stream's reads into lines, redacts them and pushes them into
/// a ring.
#[derive(Debug)]
pub struct Lines {
    ring: LogRing,
    redactor: Arc<Redactor>,
    buf: Vec<u8>,
    /// The current line was cut: drop the rest of it.
    dropping: bool,
}

impl Lines {
    pub fn new(ring: LogRing, redactor: Arc<Redactor>) -> Lines {
        Lines {
            ring,
            redactor,
            buf: Vec::new(),
            dropping: false,
        }
    }

    /// Feeds one read.
    pub fn feed(&mut self, mut data: &[u8]) {
        // Asked once a read, not once a line.
        let shows = (self.ring.shows)();
        while !data.is_empty() {
            let newline = data.iter().position(|&b| b == b'\n');
            let take = newline.map_or(data.len(), |n| n + 1);
            let (chunk, rest) = data.split_at(take);
            data = rest;
            if !self.dropping {
                self.buf.extend_from_slice(chunk);
            }
            if newline.is_some() {
                if !self.dropping {
                    self.emit(false, shows);
                }
                self.buf.clear();
                self.dropping = false;
            } else if self.buf.len() >= LINE_BYTES + MAX_SECRET {
                self.emit(true, shows);
                self.buf.clear();
                self.dropping = true;
            }
        }
    }

    /// Pushes a line left without a newline (the stream ended).
    pub fn finish(&mut self) {
        if !self.buf.is_empty() && !self.dropping {
            self.emit(false, (self.ring.shows)());
        }
        self.buf.clear();
        self.dropping = false;
    }

    /// `fed`: the line was cut where it was read, so its text runs at
    /// least [`MAX_SECRET`] past what's kept.
    fn emit(&mut self, fed: bool, shows: bool) {
        let text = String::from_utf8_lossy(&self.buf);
        let text = clean(text.trim_end_matches(['\n', '\r']));
        let text = text.as_str();
        let cut = fed || text.len() > LINE_BYTES;
        // Only raw text before the cut can reach the ring; known secrets
        // are found over the whole window. A cut line also loses the word
        // the cut falls in, or, in a word too long for that, its last part,
        // so the scrubber never reads part of a value.
        let keep = if cut { word_cut(text, fed) } else { text.len() };
        let line = self.redactor.redact_to(text, keep);
        let full = lodestar_log::url::scrub_text(&line);
        let hidden = kinds::hide(&full);
        // Redaction has read the line as cleaned; only then are runs of
        // spaces folded.
        let full = shows.then(|| fold_spaces(&finish(full, cut)));
        self.ring.push(Line {
            hidden: fold_spaces(&finish(hidden, cut)),
            full,
        });
    }
}

/// Where a cut line's kept text ends: before the word that crosses the
/// cut, if that word starts within [`MAX_SECRET`] bytes of it, and
/// otherwise after the last space, quote, bracket, slash or list
/// punctuation before it. The cut is [`LINE_BYTES`], and, for a line cut where it was
/// read (`fed`), at least [`MAX_SECRET`] before the text's end, so a
/// known secret crossing it is always whole in the window.
fn word_cut(text: &str, fed: bool) -> usize {
    let mut cut = LINE_BYTES.min(text.len());
    if fed {
        cut = cut.min(text.len().saturating_sub(MAX_SECRET));
    }
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let crosses = text[cut..]
        .chars()
        .next()
        .is_some_and(|c| !c.is_whitespace());
    if !crosses {
        return cut;
    }
    let floor = cut.saturating_sub(MAX_SECRET);
    match text[..cut].rfind(char::is_whitespace) {
        Some(at) if at >= floor => at,
        _ => text[..cut].trim_end_matches(|c: char| !ends_part(c)).len(),
    }
}

/// `line` within [`LINE_BYTES`] (replacements can lengthen it; what's
/// trimmed is already redacted), marked if it was cut.
fn finish(mut line: String, cut: bool) -> String {
    if cut || line.len() > LINE_BYTES {
        let mut at = LINE_BYTES.min(line.len());
        while !line.is_char_boundary(at) {
            at -= 1;
        }
        line.truncate(at);
        line.push_str(CUT);
    }
    line
}

/// `line` with each run of spaces folded to one.
fn fold_spaces(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut space = false;
    for c in line.chars() {
        if c == ' ' && space {
            continue;
        }
        space = c == ' ';
        out.push(c);
    }
    out
}

/// Where a long word's kept part may end, at a cut inside it.
fn ends_part(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '"' | '\''
                | '`'
                | '<'
                | '>'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | ','
                | ';'
                | '/'
                | '\\'
        )
}

/// Characters that aren't printable text (the Unicode Cc, Cf, Zl and Zp
/// categories, tab aside) never reach the ring or whoever shows it. Each
/// becomes spaces rather than vanishing, so it still separates words (a
/// short secret is matched as a whole word), one for each of its bytes, so
/// the line keeps its length and the cut its look-ahead. [`Lines`] folds
/// each run of spaces to one once the line is redacted ([`fold_spaces`]).
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if (c != '\t' && c.is_control()) || unprintable(c) {
            out.extend(std::iter::repeat_n(' ', c.len_utf8()));
        } else {
            out.push(c);
        }
    }
    out
}

/// The Unicode Cf, Zl and Zp characters, as of Unicode 16, but the
/// zero-width joiner and non-joiner, which some scripts need.
fn unprintable(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'
            | '\u{200E}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn lines_with(secrets: &[&str]) -> (LogRing, Lines) {
        let secrets: Vec<Secret> = secrets.iter().map(|s| Secret::new(*s)).collect();
        let ring = LogRing::default();
        let lines = Lines::new(ring.clone(), Arc::new(Redactor::new(&secrets)));
        (ring, lines)
    }

    #[test]
    fn a_secret_split_across_two_reads_is_redacted() {
        let (ring, mut lines) = lines_with(&["s3cr3t-Value-42"]);
        lines.feed(b"login with s3cr3t-Va");
        lines.feed(b"lue-42 ok\nnext\n");
        assert_eq!(ring.lines(), ["login with [redacted] ok", "next"]);
    }

    #[test]
    fn common_shapes_are_redacted() {
        let r = Redactor::new([]);
        assert_eq!(
            r.redact("GET /x?apikey=abc123&q=1"),
            "GET /x?apikey=[redacted]&q=1"
        );
        assert_eq!(
            r.redact("Authorization: Basic dXNlcjpwYXNz"),
            "Authorization: [redacted]"
        );
        assert_eq!(
            r.redact(r#"{"Password": "hunter22"}"#),
            r#"{"Password": "[redacted]"}"#
        );
        assert_eq!(r.redact("X-Api-Key: 0123abcd"), "X-Api-Key: [redacted]");
        assert_eq!(r.redact("api_key = zzz; ok"), "api_key = [redacted]; ok");
        assert_eq!(r.redact("Set-Cookie: SID=abc"), "Set-Cookie: [redacted]");
        assert_eq!(
            r.redact("token=a password=b"),
            "token=[redacted] password=[redacted]"
        );
        // Not keys: part of a longer word, or no separator.
        assert_eq!(
            r.redact("passport=1 password reset"),
            "passport=1 password reset"
        );
        assert_eq!(r.redact("bypass=yes"), "bypass=yes");
    }

    #[test]
    fn short_secrets_are_matched_as_whole_tokens_only() {
        let (ring, mut lines) = lines_with(&["abc", "longer-secret"]);
        lines.feed(b"abc longer-secret abcd xabc (abc)\n");
        assert_eq!(
            ring.lines(),
            ["[redacted] [redacted] abcd xabc ([redacted])"]
        );
    }

    #[test]
    fn earlier_redactions_pull_no_secret_prefix_under_the_cut() {
        // Each replacement shortens the line; a secret partly past the
        // window must still not show at the cut.
        let s = "S".repeat(50) + &"T".repeat(50);
        let (ring, mut lines) = lines_with(&[&s]);
        let mut line = s.repeat(6).into_bytes();
        line.extend_from_slice(&[b'a'; 8054]);
        line.extend_from_slice(&s.as_bytes()[..50]);
        for chunk in line.chunks(13) {
            lines.feed(chunk);
        }
        let got = ring.lines();
        assert_eq!(got.len(), 1);
        assert!(!got[0].contains('S'), "a prefix leaked");
        assert!(!got[0].contains('T'));
    }

    #[test]
    fn every_cookie_pair_is_redacted() {
        let r = Redactor::new([]);
        assert_eq!(
            r.redact("Cookie: SID=x; other_session=y"),
            "Cookie: [redacted]"
        );
    }

    #[test]
    fn a_secret_containing_another_is_redacted_whole() {
        let (ring, mut lines) = lines_with(&["secret1", "secret1-and-more"]);
        lines.feed(b"x secret1-and-more y\n");
        assert_eq!(ring.lines(), ["x [redacted] y"]);
    }

    #[test]
    fn a_long_line_is_cut_and_the_rest_dropped() {
        let (ring, mut lines) = lines_with(&[]);
        for _ in 0..1000 {
            lines.feed(b"xyz words ");
        }
        lines.feed(b"tail\nnext line\n");
        let got = ring.lines();
        assert_eq!(got.len(), 2);
        assert!(got[0].len() <= LINE_BYTES + CUT.len());
        assert!(got[0].len() > LINE_BYTES - MAX_SECRET);
        assert!(got[0].ends_with(CUT));
        assert_eq!(got[1], "next line");
    }

    #[test]
    fn a_secret_at_the_cut_leaves_no_prefix() {
        let secret = "Z9-secret-at-the-cut-Z9";
        let (ring, mut lines) = lines_with(&[secret]);
        let mut line = vec![b'a'; LINE_BYTES - 5];
        line.extend_from_slice(secret.as_bytes());
        line.extend_from_slice(&[b'b'; MAX_SECRET]);
        line.push(b'\n');
        for chunk in line.chunks(7) {
            lines.feed(chunk);
        }
        let got = ring.lines();
        assert_eq!(got.len(), 1);
        assert!(!got[0].contains("Z9-"), "a prefix leaked");
        assert!(got[0].len() <= LINE_BYTES + CUT.len());
    }

    #[test]
    fn the_ring_stays_within_its_cap() {
        let ring = LogRing::with_capacity(100);
        let mut lines = Lines::new(ring.clone(), Arc::new(Redactor::default()));
        for i in 0..50 {
            lines.feed(format!("line number {i}\n").as_bytes());
        }
        assert!(ring.bytes() <= 100);
        let got = ring.lines();
        assert_eq!(got.last().map(String::as_str), Some("line number 49"));
        assert_eq!(
            ring.bytes(),
            got.iter().map(|l| l.len() + LINE_OVERHEAD).sum::<usize>()
        );
    }

    #[test]
    fn the_default_ring_is_one_megabyte() {
        let ring = LogRing::default();
        let mut lines = Lines::new(ring.clone(), Arc::new(Redactor::default()));
        let line = [b'x'; 1000];
        for _ in 0..2000 {
            lines.feed(&line);
            lines.feed(b"\n");
        }
        assert!(ring.bytes() <= RING_BYTES);
        assert!(ring.bytes() > RING_BYTES - 1000 - LINE_OVERHEAD);
    }

    #[test]
    fn a_flood_of_empty_lines_stays_within_the_cap() {
        let ring = LogRing::with_capacity(10 * LINE_OVERHEAD);
        let mut lines = Lines::new(ring.clone(), Arc::new(Redactor::default()));
        lines.feed(&[b'\n'; 10_000]);
        assert_eq!(ring.lines().len(), 10);
        assert_eq!(ring.bytes(), 10 * LINE_OVERHEAD);
    }

    #[test]
    fn control_characters_are_stripped() {
        let (ring, mut lines) = lines_with(&[]);
        lines.feed("a\u{1b}[31mred\u{7}\tb\u{9b}c\u{7f}\rd\n".as_bytes());
        assert_eq!(ring.lines(), ["a [31mred \tb c d"]);
    }

    #[test]
    fn a_stripped_character_leaves_one_space_and_the_joiners_stay() {
        let (ring, mut lines) = lines_with(&[]);
        lines.feed("a\u{202e}b\u{2028}\u{2029}c\u{200d}d\u{200c}e\n".as_bytes());
        assert_eq!(ring.lines(), ["a b c\u{200d}d\u{200c}e"]);
    }

    #[test]
    fn a_stripped_control_byte_still_separates_a_short_secret() {
        let (ring, mut lines) = lines_with(&["ab12"]);
        lines.feed(b"user\x07ab12\n");
        assert_eq!(ring.lines(), ["user [redacted]"]);
    }

    #[test]
    fn non_utf8_output_is_read_lossily() {
        let (ring, mut lines) = lines_with(&[]);
        lines.feed(&[0xff, 0xfe, b'o', b'k', 0xc3]);
        lines.feed(b"\r\n");
        lines.feed(b"unterminated");
        lines.finish();
        assert_eq!(ring.lines(), ["\u{fffd}\u{fffd}ok\u{fffd}", "unterminated"]);
    }

    /// A ring whose data kinds show while the flag is set.
    fn switched(on: bool) -> (Arc<AtomicBool>, LogRing) {
        let flag = Arc::new(AtomicBool::new(on));
        let f = Arc::clone(&flag);
        let ring = LogRing::with_shows(RING_BYTES, Arc::new(move || f.load(Ordering::SeqCst)));
        (flag, ring)
    }

    #[test]
    fn the_data_kinds_show_only_while_the_live_log_shows_them() {
        let (flag, ring) = switched(false);
        let mut lines = Lines::new(ring.clone(), Arc::new(Redactor::default()));
        lines.feed(b"a \"x y\" at /p/q ok\n");
        // Kept hidden only: turning the kinds on later doesn't reveal it.
        flag.store(true, Ordering::SeqCst);
        lines.feed(b"b \"x y\" at /p/q ok\n");
        assert_eq!(
            ring.lines(),
            ["a \"[hidden]\" at [hidden]", "b \"x y\" at /p/q ok"]
        );
        // Turned off again: every line reads hidden at once.
        flag.store(false, Ordering::SeqCst);
        assert_eq!(
            ring.lines(),
            ["a \"[hidden]\" at [hidden]", "b \"[hidden]\" at [hidden]"]
        );
    }

    #[test]
    fn both_forms_count_against_the_cap() {
        let (_, ring) = switched(true);
        let mut lines = Lines::new(ring.clone(), Arc::new(Redactor::default()));
        lines.feed(b"at /p ok\n");
        let line = "at [hidden]".len() + "at /p ok".len() + LINE_OVERHEAD;
        assert_eq!(ring.bytes(), line);
    }

    #[test]
    fn a_cut_line_drops_the_word_the_cut_falls_in() {
        let (ring, mut lines) = lines_with(&[]);
        let mut line = vec![b'x'; LINE_BYTES - 10];
        line.extend_from_slice(b" ");
        line.extend_from_slice(&[b'y'; 40]);
        line.extend_from_slice(&[b' '; MAX_SECRET + 10]);
        line.push(b'\n');
        lines.feed(&line);
        let got = ring.lines();
        assert_eq!(got.len(), 1);
        assert!(!got[0].contains('y'));
        assert!(got[0].ends_with(CUT));
    }

    #[test]
    fn structured_values_are_redacted_and_bare_words_are_not() {
        let r = Redactor::new([]);
        assert_eq!(r.redact(r#"{"value": "x1"}"#), r#"{"value": "[redacted]"}"#);
        assert_eq!(r.redact("value: 3"), "value: 3");
    }

    /// A generated secret: letters and digits, at least one digit.
    fn secret() -> impl Strategy<Value = String> {
        "[A-Za-z]{8,16}[0-9]{2,6}[A-Za-z0-9]{6,12}"
    }

    /// Ordinary text around it, with its own spaces and punctuation.
    fn around() -> impl Strategy<Value = String> {
        "[a-z ,.:=]{0,30}"
    }

    /// Credential names as programs spell them.
    const NAMES: [&str; 18] = [
        "password",
        "Password",
        "passwd",
        "pass",
        "pwd",
        "apikey",
        "api_key",
        "api-key",
        "ApiKey",
        "token",
        "access_token",
        "accessToken",
        "secret",
        "client_secret",
        "sid",
        "session",
        "SESSION",
        "PASSWORD",
    ];

    /// Header and field prefixes that carry a credential to the line's end.
    const PREFIXES: [&str; 9] = [
        "Authorization: Bearer ",
        "Authorization: Basic ",
        "authorization: ",
        "Proxy-Authorization: Basic ",
        "X-Api-Key: ",
        "x-api-key=",
        "Cookie: a=1; b=",
        "Set-Cookie: ",
        "cookies: ",
    ];

    /// URL schemes.
    const SCHEMES: [&str; 5] = ["http", "https", "ws", "wss", "ftp"];

    /// The generated secret `s` in one of many shapes a credential takes in
    /// a program's output: a name and value in text, JSON or a dict, a
    /// header, a URL's user info, path or query, or a structured value.
    fn credential_in_context(pick: (usize, usize, usize), s: &str) -> String {
        let (form, name, other) = pick;
        let n = NAMES[name % NAMES.len()];
        let scheme = SCHEMES[other % SCHEMES.len()];
        match form % 20 {
            0 => format!("{n}={s}"),
            1 => format!("{n}: {s}"),
            2 => format!("{n} = {s};"),
            3 => format!(r#""{n}":"{s}""#),
            4 => format!(r#"{{"{n}": "{s}", "x": 1}}"#),
            5 => format!("{{'{n}': '{s}'}}"),
            6 => format!("a=1&{n}={s}&b=2"),
            7 => format!("{}{s}", PREFIXES[other % PREFIXES.len()]),
            8 => format!("{scheme}://u:{s}@h.example/p"),
            9 => format!("{scheme}://{s}@h.example:8080/"),
            10 => format!("({scheme}://user:{s}@h.example)"),
            11 => format!("{scheme}://h.example/a/{s}/b.bin"),
            12 => format!("{scheme}://h.example/{s}"),
            13 => format!("{scheme}://h.example/p?{n}={s}&q=1"),
            14 => format!("{scheme}://h.example/p?x={s}"),
            15 => format!(r#"[{{"name":"n","value":"{s}"}}]"#),
            16 => format!(r#""value": "{s}","#),
            17 => format!(r#"{{"k": [{{"value": "{s}"}}]}}"#),
            18 => format!("url='{scheme}://u:{s}@h.example/'"),
            _ => format!(r#"{{"url": "{scheme}://h.example/x/{s}"}}"#),
        }
    }

    /// One character from the Unicode Cc, Cf, Zl and Zp categories, tab
    /// aside.
    fn unprintable_char() -> impl Strategy<Value = char> {
        "[\\p{Cc}\\p{Cf}\\p{Zl}\\p{Zp}]".prop_map(|s| match s.chars().next() {
            // Tab and the joiners stay; NUL stands in for them.
            Some('\t' | '\u{200C}' | '\u{200D}') | None => '\u{0}',
            Some(c) => c,
        })
    }

    proptest! {
        #[test]
        fn ring_lines_hold_no_credential(
            s in secret(),
            pick in (0usize..20, 0usize..18, 0usize..45),
            before in around(),
            after in around(),
            split in 0usize..200,
            shows in any::<bool>(),
            odd in prop::option::of((
                // Not a newline, which would end the line there.
                prop_oneof![unprintable_char(), Just('\u{200C}'), Just('\u{200D}')]
                    .prop_map(|c| if c == '\n' { '\u{0}' } else { c }),
                0usize..120,
            )),
        ) {
            let line = format!("{before} {} {after}\n", credential_in_context(pick, &s));
            // A character that isn't printable text, or a joiner, beside a
            // separator (`=` or `:`, not inside a URL), as some programs
            // print around field names.
            let line = match odd {
                Some((c, pick)) => {
                    let at: Vec<usize> = line
                        .char_indices()
                        .filter(|(i, ch)| {
                            let word = line[..*i].rsplit(char::is_whitespace).next();
                            let in_url = word.is_some_and(|w| w.contains("://"));
                            matches!(ch, '=' | ':') && !in_url && !line[*i..].starts_with("://")
                        })
                        .flat_map(|(i, ch)| [i, i + ch.len_utf8()])
                        .collect();
                    match at.get(pick % at.len().max(1)) {
                        Some(&i) => format!("{}{c}{}", &line[..i], &line[i..]),
                        None => line,
                    }
                }
                None => line,
            };
            let (_, ring) = switched(shows);
            let mut lines = Lines::new(ring.clone(), Arc::new(Redactor::default()));
            let at = split.min(line.len());
            lines.feed(&line.as_bytes()[..at]);
            lines.feed(&line.as_bytes()[at..]);
            for l in ring.lines() {
                prop_assert!(!l.contains(&s), "{line:?} -> {l:?}");
            }
        }

        #[test]
        fn a_known_secret_never_reaches_the_ring(
            s in secret(),
            before in around(),
            after in around(),
            split in 0usize..120,
        ) {
            let line = format!("{before}{s}{after}\n");
            let (ring, mut lines) = lines_with(&[s.as_str()]);
            let at = split.min(line.len());
            lines.feed(&line.as_bytes()[..at]);
            lines.feed(&line.as_bytes()[at..]);
            prop_assert!(ring.lines().iter().all(|l| !l.contains(&s)));
        }

        #[test]
        fn ring_lines_hold_only_printable_text(
            parts in prop::collection::vec(("\\PC{0,8}", unprintable_char()), 0..12),
        ) {
            let mut text = String::new();
            for (p, c) in &parts {
                text.push_str(p);
                text.push(*c);
            }
            text.push('\n');
            let (_, ring) = switched(true);
            let mut lines = Lines::new(ring.clone(), Arc::new(Redactor::default()));
            lines.feed(text.as_bytes());
            for l in ring.lines() {
                for (_, c) in &parts {
                    prop_assert!(!l.contains(*c), "U+{:04X} in {l:?}", u32::from(*c));
                }
            }
        }

        #[test]
        fn a_known_secret_at_the_read_cut_leaves_no_prefix(
            s in secret(),
            wide in prop::collection::vec(unprintable_char(), 0..700),
            over in 1usize..12,
            filler in prop::sample::select(vec!['.', 'w', ' ']),
        ) {
            let mut line: String = wide.iter().filter(|c| **c != '\n').collect();
            let fill = (LINE_BYTES + MAX_SECRET).saturating_sub(line.len() + over);
            line.extend(std::iter::repeat_n(filler, fill));
            line.push_str(&s);
            line.push('\n');
            let (ring, mut lines) = lines_with(&[s.as_str()]);
            // A byte a read, so the line is cut exactly where it was read.
            for chunk in line.as_bytes().chunks(1) {
                lines.feed(chunk);
            }
            for l in ring.lines() {
                prop_assert!(!l.contains(&s[..6]), "a prefix leaked");
            }
        }

        #[test]
        fn a_credential_at_the_cut_leaves_no_part(
            s in secret(),
            offset in 0usize..48,
            word in any::<bool>(),
            dotted in any::<bool>(),
        ) {
            // One long unbroken value whose generated secret crosses the cut.
            let lead = if word { " " } else { "x=" };
            let mut text = format!("{lead}https://h.example/");
            let room = LINE_BYTES.saturating_sub(text.len() + offset);
            text.extend(std::iter::repeat_n("p/", room / 2));
            if dotted {
                text.push_str("aa.");
            }
            text.push_str(&s);
            text.push_str("/f.bin\n");
            let (_, ring) = switched(true);
            let mut lines = Lines::new(ring.clone(), Arc::new(Redactor::default()));
            lines.feed(text.as_bytes());
            for l in ring.lines() {
                for part in s.as_bytes().windows(8) {
                    let part = std::str::from_utf8(part).unwrap();
                    prop_assert!(!l.contains(part), "{part} leaked");
                }
            }
        }

        #[test]
        fn no_line_passes_the_cut(text in "[ -~\u{e9}\u{4e2d}]{0,400}", reps in 1usize..60) {
            let (_, ring) = switched(true);
            let mut lines = Lines::new(ring.clone(), Arc::new(Redactor::default()));
            for _ in 0..reps {
                lines.feed(text.as_bytes());
            }
            lines.finish();
            for l in ring.lines() {
                prop_assert!(l.len() <= LINE_BYTES + CUT.len());
            }
        }
    }
}
