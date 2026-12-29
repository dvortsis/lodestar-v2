//! Typeahead (§8, §10.4, B7): what to offer for the token being typed.
//!
//! - **Field names** for a partial word, from the query language's own
//!   field table.
//! - **Field values** after `field:`, from that field's term dictionary,
//!   with the number of torrents the request may see.
//! - **Titles** from the parsed-title FST ([`titles`]), by prefix.
//! - **Smart chips:** a bare token the release parser or the extension
//!   table recognises (`2160p`, `x265`, `mkv`, `2020`), as its field form.
//! - **Did you mean:** a near field name for an unknown one, and, when
//!   the whole query finds fewer than [`FEW`] torrents, fuzzy
//!   alternatives for its rare words from the term dictionaries.
//!
//! **Visibility.** Nothing is offered that only torrents the base query
//! hides carry (filter-hidden ones unless asked, Adult unless shown):
//! value and chip counts and every existence check run the request's
//! base query ([`Request::restrict`], the one `/search` runs), and
//! titles are counted per visibility class in the FST, then checked
//! against the index before they're offered, so a title hidden since
//! the last build is never offered. Quarantined (sealed) names are never
//! stored or indexed, so they can't be offered.
//!
//! Ranges are character offsets into the query, so the client never
//! tokenises it again.

pub(crate) mod caret;
mod counts;
mod fuzzy;
#[cfg(test)]
mod reference;
pub mod titles;

use std::collections::HashMap;

use lodestar_classify::{Category, ContentType};
use tantivy::schema::Field;
use tantivy::{Searcher, SegmentReader, Term};

use crate::cancel::CancelToken;
use crate::compile::ABSENT;
use crate::index::{Compiled, Error, Result, STEM_FALLBACK_BELOW, SearchIndex};
use crate::query::{self, FieldKind, MAX_QUERY_BYTES, Node, NumField, TagKey, TextField};
use crate::tokenizer;
use caret::{Context, Raw, RawKind};
pub use titles::{Shown, Title, TitleSet, Titles, fold};

/// Items per response by default, and at most.
pub const DEFAULT_LIMIT: usize = 8;
pub const MAX_LIMIT: usize = 20;
/// "Few hits": a query finding fewer torrents gets "did you mean" (the
/// same line as the stem fallback, §8).
pub const FEW: usize = STEM_FALLBACK_BELOW;
/// Words of a title being typed, at most.
const TITLE_WORDS: usize = 6;
/// Titles need this many folded characters typed.
const TITLE_MIN_CHARS: usize = 2;
/// Field names, chips and "did you mean" items offered, at most.
const MAX_FIELDS: usize = 4;
const MAX_CHIPS: usize = 2;
const MAX_DID_YOU_MEAN: usize = 3;
/// Values whose count is taken, at most, before giving up on filling
/// the list (values only hidden torrents carry count 0 and are dropped).
const MAX_COUNTED: usize = 48;
/// Terms read per segment for a value prefix or a fuzzy word.
const MAX_TERMS: usize = 4096;
/// Words "did you mean" looks for corrections of, nearest the caret.
const FUZZY_WORDS: usize = 2;
/// Fuzzy candidates checked against the index per word.
const FUZZY_CHECKED: usize = 4;
/// A title's live count is checked up to this many torrents per offered
/// title: a keystroke never walks a huge title's whole match list.
const LIVE_CAP: usize = 1000;
/// Spare titles looked up beyond the limit, for those the existence
/// check drops.
const TITLE_SPARE: usize = 4;

/// What an item offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    DidYouMean,
    Chip,
    Field,
    Value,
    Title,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Field => "field",
            Kind::Value => "value",
            Kind::Title => "title",
            Kind::Chip => "chip",
            Kind::DidYouMean => "did_you_mean",
        }
    }
}

/// One suggestion: put `insert` in place of the query's characters
/// `replace.0..replace.1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub kind: Kind,
    /// What to show: the value, title or field, or for "did you mean"
    /// the whole corrected query.
    pub text: String,
    pub insert: String,
    /// Character offsets in the query, end exclusive.
    pub replace: (usize, usize),
    /// Torrents it would find, among those the request may see.
    pub count: Option<u64>,
    /// `count` isn't an exact count of those torrents: a title's above
    /// 1,000 comes from the title set rather than a live count (shown
    /// with "≈", as an estimated search total is, §8). Every other count
    /// is exact (a title set a build behind can still undercount a title
    /// newer torrents share, as before, until its next build).
    pub count_approx: bool,
}

/// A suggest request.
pub struct Request<'a> {
    pub q: &'a str,
    /// The caret, in characters; the end when `None` or past it.
    pub pos: Option<usize>,
    pub limit: usize,
    /// What the base query shows, for the title counts.
    pub shown: Shown,
    /// The base query of a clause (`/search`'s, with the hidden-torrent
    /// and Adult clauses): every count and existence check runs it.
    pub restrict: &'a (dyn Fn(Node) -> Node + Sync),
    /// Unix seconds, for relative dates in the query.
    pub now: i64,
}

impl std::fmt::Debug for Request<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("q", &self.q)
            .field("pos", &self.pos)
            .field("limit", &self.limit)
            .field("shown", &self.shown)
            .finish_non_exhaustive()
    }
}

/// Everything one request reads: one snapshot of the index.
struct Cx<'a> {
    index: &'a SearchIndex,
    searcher: Searcher,
    req: &'a Request<'a>,
    cancel: &'a CancelToken,
}

/// The suggestions for `req`, at most `req.limit` (1–[`MAX_LIMIT`]):
/// "did you mean" first, then chips, field names, values and titles.
pub fn suggest(
    index: &SearchIndex,
    req: &Request<'_>,
    cancel: &CancelToken,
) -> Result<Vec<Suggestion>> {
    let q = req.q;
    let limit = req.limit.clamp(1, MAX_LIMIT);
    if q.len() > MAX_QUERY_BYTES || q.trim().is_empty() {
        return Ok(Vec::new());
    }
    let caret = req
        .pos
        .and_then(|p| caret::byte_at(q, p))
        .unwrap_or(q.len());
    let toks = caret::split(q);
    let at = caret::at(q, &toks, caret);
    let cx = Cx {
        index,
        searcher: index.searcher(),
        req,
        cancel,
    };
    let mut out = Vec::new();
    // The word being typed, when it starts a title: not a misspelling.
    let mut typing_title = None;
    let span = |r: (usize, usize)| (caret::chars(q, r.0), caret::chars(q, r.1));
    match &at.context {
        Context::None => {}
        Context::Word {
            replace,
            partial,
            word,
        } => {
            out.extend(chips(&cx, word, at.in_file, span(*replace))?);
            out.extend(field_names(
                partial,
                at.in_file,
                req.shown.adult,
                span(*replace),
            ));
            if !at.in_file
                && let Some(i) = at.token
            {
                for start in caret::title_runs(q, &toks, i, TITLE_WORDS) {
                    let found = titles(&cx, &q[start..caret], span((start, replace.1)), limit)?;
                    if !found.is_empty() {
                        out.extend(found);
                        typing_title = Some(i);
                        break;
                    }
                }
            }
        }
        Context::Field {
            replace,
            name,
            kind,
            partial,
            name_only,
        } => {
            if *name_only {
                let colon = replace.0 + name.len() + 1;
                out.extend(field_names(
                    partial,
                    at.in_file,
                    req.shown.adult,
                    span((replace.0, colon)),
                ));
            } else if *kind == FieldKind::Text(TextField::Title) && !at.in_file {
                out.extend(titles(&cx, partial, span(*replace), limit)?);
            } else {
                out.extend(values(
                    &cx,
                    name,
                    *kind,
                    partial,
                    at.in_file,
                    span(*replace),
                    limit,
                )?);
            }
        }
        Context::Phrase { replace, partial } => {
            if !at.in_file {
                out.extend(titles(&cx, partial, span(*replace), limit)?);
            }
        }
    }
    // The word the caret ends is still being typed: a prefix, not a
    // misspelling (a title it starts is offered instead).
    let typing = typing_title.or(at.token.filter(|&i| toks[i].end == caret));
    let mut dym = did_you_mean(&cx, &toks, caret, typing)?;
    dym.append(&mut out);
    let mut out = dym;
    // One item per insertion, the first kept.
    let mut seen = std::collections::HashSet::new();
    out.retain(|s| seen.insert((s.replace, s.insert.clone())));
    out.truncate(limit);
    Ok(out)
}

// ---- counting ---------------------------------------------------------------

impl Cx<'_> {
    /// `node` as the base query runs it, compiled. Its `file:(…)`
    /// clauses run on the file index under the request's token.
    fn compiled(&self, node: Node) -> Result<Compiled> {
        self.index
            .query_cancelled(&(self.req.restrict)(node), self.req.now, 0, self.cancel)
    }

    /// Torrents the request may see that each of `nodes` matches.
    fn visible(&self, nodes: Vec<Node>) -> Result<Vec<u64>> {
        let queries = nodes
            .into_iter()
            .map(|n| self.compiled(n))
            .collect::<Result<Vec<_>>>()?;
        counts::exact(&self.searcher, &queries, self.cancel)
    }

    /// Torrents the request may see that each node matches, up to its
    /// bound.
    fn count_up_to(&self, nodes: Vec<(Node, usize)>) -> Result<Vec<usize>> {
        let queries = nodes
            .into_iter()
            .map(|(node, n)| Ok((self.compiled(node)?, n)))
            .collect::<Result<Vec<_>>>()?;
        counts::up_to(&self.searcher, &queries, self.cancel)
    }

    /// `(term text, doc freq)` for terms of `field` starting with
    /// `prefix`, summed over segments (deleted documents included: it's
    /// only for ordering candidates).
    fn prefixed(&self, field: Field, prefix: &str) -> Result<Vec<(String, u64)>> {
        let mut by: HashMap<String, u64> = Default::default();
        if field == ABSENT {
            return Ok(Vec::new());
        }
        for seg in self.searcher.segment_readers() {
            self.cancel.check()?;
            let inv = seg.inverted_index(field)?;
            let mut s = inv
                .terms()
                .range()
                .ge(prefix.as_bytes())
                .into_stream()
                .map_err(Error::Io)?;
            let mut read = 0;
            while let Some((k, info)) = s.next() {
                if !k.starts_with(prefix.as_bytes()) || read == MAX_TERMS {
                    break;
                }
                read += 1;
                if let Ok(t) = std::str::from_utf8(k) {
                    *by.entry(t.to_owned()).or_default() += u64::from(info.doc_freq);
                }
            }
        }
        Ok(by.into_iter().collect())
    }
}

// ---- field names ------------------------------------------------------------

/// Fields a `file:(…)` group takes (`files::file_clause_ok`).
fn file_field(kind: FieldKind) -> bool {
    matches!(
        kind,
        FieldKind::Text(TextField::Name | TextField::Path)
            | FieldKind::Ext
            | FieldKind::Num(NumField::Size)
    )
}

/// Whether `node` has an Adult clause (`adult:…`, `type:adult`), either
/// way round: while Adult is hidden nothing offers one (§20.9).
fn names_adult(node: &Node) -> bool {
    match node {
        Node::Tag {
            key: TagKey::Adult, ..
        } => true,
        Node::Tag {
            key: TagKey::Type,
            any,
        } => any.iter().any(|t| t == ContentType::Adult.as_str()),
        Node::And { of } | Node::Or { of } => of.iter().any(names_adult),
        Node::Not { of } => names_adult(of),
        _ => false,
    }
}

/// The field names `partial` starts; `adult:` only while Adult is shown.
fn field_names(
    partial: &str,
    in_file: bool,
    adult: bool,
    replace: (usize, usize),
) -> Vec<Suggestion> {
    let p = partial.to_ascii_lowercase();
    if p.is_empty() || !query::is_field_name(&p) {
        return Vec::new();
    }
    let mut found: Vec<(usize, &str)> = query::FIELDS
        .iter()
        .enumerate()
        .filter(|(_, (name, kind))| {
            name.starts_with(&p)
                && !matches!(kind, FieldKind::Later(_))
                && (adult || !matches!(kind, FieldKind::Tag(TagKey::Adult)))
                && (!in_file || file_field(*kind))
        })
        .map(|(i, (name, _))| (i, *name))
        .collect();
    // The exact name first, then shorter names, then the table's order.
    found.sort_by_key(|(i, name)| (*name != p, name.len(), *i));
    found
        .into_iter()
        .take(MAX_FIELDS)
        .map(|(_, name)| Suggestion {
            kind: Kind::Field,
            text: format!("{name}:"),
            insert: format!("{name}:"),
            replace,
            count: None,
            count_approx: false,
        })
        .collect()
}

// ---- values -----------------------------------------------------------------

/// Whether `value` can be written after `field:{head}` and reads back
/// as itself (the last of the list, after a head).
fn writable(name: &str, head: &str, value: &str, alone: &Node) -> bool {
    if value.is_empty() || value.contains(|c: char| c.is_whitespace() || "()\"|,".contains(c)) {
        return false;
    }
    match query::parse(&format!("{name}:{head}{value}")) {
        Ok(Node::Ext { any } | Node::Tag { any, .. }) if !head.is_empty() => {
            any.last().is_some_and(|v| v == value)
        }
        Ok(n) => n == *alone,
        Err(_) => false,
    }
}

fn values(
    cx: &Cx<'_>,
    name: &str,
    kind: FieldKind,
    partial: &str,
    in_file: bool,
    replace: (usize, usize),
    limit: usize,
) -> Result<Vec<Suggestion>> {
    // `ext:mkv,mp`: complete the last of the list.
    let (head, last) = match partial.rfind(',') {
        Some(i) => (&partial[..=i], &partial[i + 1..]),
        None => ("", partial),
    };
    let last = last.to_lowercase();
    let item = |value: &str, count: Option<u64>| Suggestion {
        kind: Kind::Value,
        text: value.to_owned(),
        insert: format!("{name}:{head}{value}"),
        replace,
        count,
        count_approx: false,
    };
    let f = cx.index.fields();
    let (field, prefix, of) = match kind {
        FieldKind::Tag(key) if !in_file => (f.tag, format!("{}:{last}", key.as_str()), Some(key)),
        FieldKind::Ext => (f.ext, last.clone(), None),
        FieldKind::Flag(flag) if !in_file => {
            let words: Vec<(&str, bool)> = [("yes", true), ("no", false)]
                .into_iter()
                .filter(|(word, _)| word.starts_with(&last))
                .collect();
            let nodes = words.iter().map(|&(_, value)| Node::Flag {
                name: flag.to_owned(),
                value,
            });
            let counts = cx.visible(nodes.collect())?;
            return Ok(words
                .iter()
                .zip(counts)
                .map(|((word, _), n)| item(word, Some(n)))
                .collect());
        }
        FieldKind::Share(_) if !in_file => {
            // A fixed list: nothing about the index to leak, and no count
            // (each would scan a column).
            return Ok(Category::ALL
                .iter()
                .map(|c| c.as_str())
                .filter(|c| c.starts_with(&last))
                .take(limit)
                .map(|c| item(c, None))
                .collect());
        }
        _ => return Ok(Vec::new()),
    };
    // A tag value (`res:1080p`), or an extension.
    let node = |v: &str| match of {
        Some(key) => Node::Tag {
            key,
            any: vec![v.to_owned()],
        },
        None => Node::Ext {
            any: vec![v.to_owned()],
        },
    };
    let strip = prefix.len() - last.len();
    let mut terms = cx.prefixed(field, &prefix)?;
    terms.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut candidates = terms
        .iter()
        .take(MAX_COUNTED)
        .map(|(term, _)| &term[strip..])
        .filter(|value| writable(name, head, value, &node(value)));
    let mut out: Vec<(u64, String)> = Vec::new();
    // As many at once as the list still lacks: those only hidden torrents
    // carry are dropped, and the next ones take their places.
    while out.len() < limit {
        let next: Vec<&str> = candidates.by_ref().take(limit - out.len()).collect();
        if next.is_empty() {
            break;
        }
        let counts = cx.visible(next.iter().map(|v| node(v)).collect())?;
        out.extend(
            counts
                .into_iter()
                .zip(next)
                .filter(|(n, _)| *n > 0)
                .map(|(n, v)| (n, v.to_owned())),
        );
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(out.into_iter().map(|(n, v)| item(&v, Some(n))).collect())
}

// ---- titles -----------------------------------------------------------------

/// The titles starting with `typed`, as `title:"…"` phrases.
fn titles(
    cx: &Cx<'_>,
    typed: &str,
    replace: (usize, usize),
    limit: usize,
) -> Result<Vec<Suggestion>> {
    let prefix = fold(typed, true);
    if prefix.trim_end().chars().count() < TITLE_MIN_CHARS {
        return Ok(Vec::new());
    }
    let Some(set) = cx.index.titles().current() else {
        return Ok(Vec::new());
    };
    let mut found = set
        .lookup(&prefix, cx.req.shown, limit + TITLE_SPARE)
        .into_iter()
        .filter_map(|t| {
            let (insert, node) = title_clause(&t.display)?;
            Some((t, insert, node))
        });
    let mut out = Vec::new();
    // As many at once as the list still lacks, as for values.
    while out.len() < limit {
        let next: Vec<_> = found.by_ref().take(limit - out.len()).collect();
        if next.is_empty() {
            break;
        }
        let live = cx.count_up_to(
            next.iter()
                .map(|(t, _, node)| (node.clone(), live_bound(t.count)))
                .collect(),
        )?;
        for ((t, insert, _), live) in next.into_iter().zip(live) {
            let Some((count, count_approx)) = title_count(t.count, live) else {
                continue;
            };
            out.push(Suggestion {
                kind: Kind::Title,
                text: t.display,
                insert,
                replace,
                count: Some(count),
                count_approx,
            });
        }
    }
    Ok(out)
}

/// The `title:"…"` clause for a title, as text and as the query it reads
/// as; `None` for one the query bar would refuse or read otherwise.
fn title_clause(display: &str) -> Option<(String, Node)> {
    let text = display
        .replace('"', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.is_empty() {
        return None;
    }
    let insert = format!("title:\"{text}\"");
    let node = Node::Phrase {
        field: TextField::Title,
        text,
    };
    let read = query::parse_with(&insert, query::Units::Typed).ok();
    (read.as_ref() == Some(&node)).then_some((insert, node))
}

/// How far a title's live count goes: to the set's count, and at most to
/// [`LIVE_CAP`].
fn live_bound(fst: u32) -> usize {
    (fst as usize).min(LIVE_CAP)
}

/// A title's count and whether it's approximate, from the title set's
/// count `fst` and `live`, the torrents the request may see now that the
/// title matches, counted up to [`live_bound`]; `None` when it has none.
///
/// The set may be a build behind: a title hidden or purged since isn't
/// offered, and its count is never more than the torrents the request may
/// see now. Under the cap the live count stands, exact. Past it the set's
/// count stands, not counted live: approximate.
fn title_count(fst: u32, live: usize) -> Option<(u64, bool)> {
    match live {
        0 => None,
        n if n < live_bound(fst) || fst as usize <= LIVE_CAP => Some((n as u64, false)),
        _ => Some((u64::from(fst), true)),
    }
}

// ---- smart chips ------------------------------------------------------------

/// The field forms of a bare token (`2160p` → `res:2160p`), from the
/// release parser's recognisers (read as the query parser reads a tag
/// value), the extension table and the content types.
pub fn chip_nodes(word: &str) -> Vec<Node> {
    let lower = word.to_lowercase();
    let mut out = Vec::new();
    if lower.is_empty() || lower.len() > 32 || lower.contains(':') {
        return out;
    }
    if lower.len() == 4 && lower.bytes().all(|b| b.is_ascii_digit()) {
        let y: u64 = lower.parse().unwrap_or(0);
        if (1900..=2099).contains(&y) {
            out.push(Node::Range {
                field: NumField::Year,
                lo: Some(y),
                hi: Some(y),
            });
        }
    }
    if let Some(node) = release_chip(word, &lower) {
        out.push(node);
    }
    // Extensions, with a letter in them: `300`, `007`, `720` are numbers
    // (and split-archive parts), not extensions anyone types.
    if lower.len() <= 10
        && lower.bytes().all(|b| b.is_ascii_alphanumeric())
        && lower.bytes().any(|b| b.is_ascii_alphabetic())
        && lodestar_classify::ext::category_of(&lower) != Category::Other
    {
        out.push(Node::Ext {
            any: vec![lower.clone()],
        });
    }
    if let Some(t) = ContentType::from_name(&lower)
        && !matches!(t, ContentType::Other | ContentType::Adult)
    {
        out.push(Node::Tag {
            key: TagKey::Type,
            any: vec![t.as_str().to_owned()],
        });
    }
    // Only forms the parser reads back as themselves.
    out.retain(|n| query::parse(&n.to_query()).ok().as_ref() == Some(n));
    out
}

/// The keys a release-parser chip may be, as the parser names them.
const CHIP_KEYS: [(TagKey, &str); 5] = [
    (TagKey::Res, "res"),
    (TagKey::Codec, "vcodec"),
    (TagKey::Hdr, "hdr"),
    (TagKey::Audio, "acodec"),
    (TagKey::Lang, "lang"),
];

/// `word` as one keyword value, when it's that value and nothing else:
/// read as the release parser reads `A [word]`, the title must stay `A`
/// and the only field it sets must be one of [`CHIP_KEYS`] (with the
/// channels an audio codec carries, `dd5.1`), with one value. So a token
/// with more in it (`Naruto.S01E02.1080p`, `x265,naruto`, `ita.eng`,
/// `x264.x265`, `naruto\u{3000}1080p`) is no chip: it would lose the rest
/// of its text.
fn release_chip(word: &str, lower: &str) -> Option<Node> {
    if word.chars().any(|c| c.is_whitespace() && !c.is_ascii()) {
        return None;
    }
    // Two values joined (`x264.x265`, `flac-mp3`) aren't one: each piece
    // would chip on its own. `h.264`, `dts-hd.ma` and `dd5.1` have one
    // such piece at most.
    let pieces: Vec<&str> = word
        .split(['.', '-', '_', '+'])
        .filter(|p| !p.is_empty())
        .collect();
    if pieces.len() > 1
        && pieces
            .iter()
            .filter(|p| release_chip(p, &p.to_lowercase()).is_some())
            .count()
            > 1
    {
        return None;
    }
    let parsed = lodestar_release_parser::parse(&format!("A [{word}]"));
    if parsed.title != "A" {
        return None;
    }
    let fields = parsed.fields();
    let mut found = None;
    for (k, v) in fields.iter().filter(|(k, _)| *k != "title") {
        // A list (`ita.eng` is `en, it`) is more than one value.
        if v.contains(", ") {
            return None;
        }
        match CHIP_KEYS.iter().find(|(_, rk)| rk == k) {
            Some((key, _)) if found.is_none() => found = Some(*key),
            None if *k == "channels" => {}
            _ => return None,
        }
    }
    let key = found?;
    if fields.iter().any(|(k, _)| *k == "channels") && key != TagKey::Audio {
        return None;
    }
    // Two-letter language codes are mostly ordinary words (`it`).
    if key == TagKey::Lang && lower.chars().count() < 3 {
        return None;
    }
    query::tag_value(key, word).map(|v| Node::Tag { key, any: vec![v] })
}

fn chips(
    cx: &Cx<'_>,
    word: &str,
    in_file: bool,
    replace: (usize, usize),
) -> Result<Vec<Suggestion>> {
    let nodes: Vec<Node> = chip_nodes(word)
        .into_iter()
        .take(MAX_CHIPS)
        .filter(|n| !in_file || matches!(n, Node::Ext { .. }))
        .collect();
    let inserts: Vec<String> = nodes.iter().map(Node::to_query).collect();
    let counts: Vec<Option<u64>> = if in_file {
        vec![None; nodes.len()]
    } else {
        cx.visible(nodes)?.into_iter().map(Some).collect()
    };
    Ok(inserts
        .into_iter()
        .zip(counts)
        .map(|(insert, count)| Suggestion {
            kind: Kind::Chip,
            text: insert.clone(),
            insert,
            replace,
            count,
            count_approx: false,
        })
        .collect())
}

// ---- did you mean -----------------------------------------------------------

/// "Did you mean" items; the token `typing` (the word being typed) isn't
/// corrected.
fn did_you_mean(
    cx: &Cx<'_>,
    toks: &[Raw],
    caret: usize,
    typing: Option<usize>,
) -> Result<Vec<Suggestion>> {
    let q = cx.req.q;
    let span = |a: usize, b: usize| (caret::chars(q, a), caret::chars(q, b));
    let mut out = Vec::new();
    // An unknown field one edit from a known one (the parser's rule).
    for t in toks.iter().filter(|t| t.kind == RawKind::Word) {
        let text = &q[t.start..t.end];
        let start = t.start + caret::negation(text);
        let body = &q[start..t.end];
        let Some((name, value)) = body.split_once(':') else {
            continue;
        };
        if !query::is_field_name(name) || query::field(name).is_some() {
            continue;
        }
        if let Some(near) = query::near_field(name) {
            let insert = format!("{near}:{value}");
            // `adul:x` → `adult:x`, `typ:adult` → `type:adult`: an
            // Adult clause, not offered while Adult is hidden.
            if !cx.req.shown.adult
                && (query::field(near) == Some(FieldKind::Tag(TagKey::Adult))
                    || query::parse(&insert).is_ok_and(|n| names_adult(&n)))
            {
                continue;
            }
            out.push(Suggestion {
                kind: Kind::DidYouMean,
                text: format!("{}{insert}{}", &q[..start], &q[t.end..]),
                insert,
                replace: span(start, t.end),
                count: None,
                count_approx: false,
            });
        }
    }
    if !out.is_empty() {
        out.truncate(MAX_DID_YOU_MEAN);
        return Ok(out);
    }
    let Ok(ast) = query::parse(q) else {
        return Ok(out);
    };
    // A `/…/` query gets no count-based offers (RX-1): counting it would
    // verify names under the regex budget each keystroke, past the
    // request's cancel, and a count cut short reads as "few results".
    if ast == Node::All || ast.has_regex() || cx.count_up_to(vec![(ast, FEW)])? == [FEW] {
        return Ok(out);
    }
    let text = cx.index.fields().text;
    // The words nearest the caret, at most [`FUZZY_WORDS`]: each costs a
    // fuzzy walk of every segment's dictionary.
    let mut words: Vec<&Raw> = toks
        .iter()
        .enumerate()
        .filter(|(i, t)| {
            t.kind == RawKind::Word
                && Some(*i) != typing
                && caret::is_title_word(&q[t.start..t.end])
        })
        .map(|(_, t)| t)
        .collect();
    words.sort_by_key(|t| t.start.abs_diff(caret).min(t.end.abs_diff(caret)));
    words.truncate(FUZZY_WORDS);
    words.sort_by_key(|t| t.start);
    let (words, misspelt): (Vec<&Raw>, Vec<Misspelt>) = words
        .into_iter()
        .filter_map(|t| {
            let toks = tokenizer::tokenize(&q[t.start..t.end]);
            let [tok] = toks.as_slice() else {
                return None;
            };
            let word = tok.text.clone();
            if !word.bytes().all(|b| b.is_ascii_lowercase()) {
                return None;
            }
            let edits = fuzzy::allowed(word.len())?;
            Some((t, Misspelt { word, edits }))
        })
        .collect();
    let fixes = corrections(cx, text, &misspelt)?;
    for (t, better) in words.into_iter().zip(fixes) {
        if let Some(better) = better {
            out.push(Suggestion {
                kind: Kind::DidYouMean,
                text: format!("{}{better}{}", &q[..t.start], &q[t.end..]),
                insert: better,
                replace: span(t.start, t.end),
                count: None,
                count_approx: false,
            });
        }
    }
    Ok(out)
}

/// A word that may be misspelt, and the edits looked for.
struct Misspelt {
    word: String,
    edits: u8,
}

/// For each of `words`, the best visible term of `field` within its edits
/// when the word is rare: fewest edits, then most documents. `None` for a
/// word that isn't rare or has none.
///
/// One edit is looked for first: a term that near comes before every one
/// two edits away, and most typing slips are one. Two edits read a good
/// part of every segment's dictionary, one only a sliver of it. That first
/// walk counts a letter of two bytes as one edit, as the ranking does
/// ([`near_terms_in`]).
fn corrections(cx: &Cx<'_>, field: Field, words: &[Misspelt]) -> Result<Vec<Option<String>>> {
    let mut out = vec![None; words.len()];
    let mut left = Vec::new();
    for (i, w) in words.iter().enumerate() {
        cx.cancel.check()?;
        // Its documents, deleted ones included. A word that isn't rare
        // needs no walk.
        let own = cx
            .searcher
            .doc_freq(&Term::from_field_text(field, &w.word))?;
        if own < FEW as u64 {
            left.push((i, own));
        }
    }
    for edits in 1..=fuzzy::MAX_EDITS {
        left.retain(|&(i, _)| edits <= words[i].edits);
        let near = near_terms(cx, field, edits, left.iter().map(|&(i, _)| &words[i]))?;
        let mut unsettled = Vec::new();
        for ((i, own), near) in left.into_iter().zip(near) {
            match best_visible(cx, &words[i].word, near, own)? {
                Best::Is(t) => out[i] = Some(t),
                Best::None => {}
                Best::Fewer => unsettled.push((i, own)),
            }
        }
        left = unsettled;
    }
    Ok(out)
}

/// For each of `words`, the terms of `field` within `edits` of it, itself
/// apart, each with its documents summed over the segments (deleted ones
/// included).
fn near_terms<'w>(
    cx: &Cx<'_>,
    field: Field,
    edits: u8,
    words: impl Iterator<Item = &'w Misspelt>,
) -> Result<Vec<HashMap<String, u64>>> {
    let words: Vec<&Misspelt> = words.collect();
    let jobs: Vec<(usize, &SegmentReader)> = (0..words.len())
        .flat_map(|w| cx.searcher.segment_readers().iter().map(move |r| (w, r)))
        .collect();
    let found = counts::spread(&cx.searcher, cx.cancel, &jobs, |&(w, seg)| {
        near_terms_in(seg, field, words[w], edits, cx.cancel)
    })?;
    let mut by = vec![HashMap::new(); words.len()];
    for ((w, _), terms) in jobs.iter().zip(found) {
        for (t, n) in terms {
            *by[*w].entry(t).or_default() += n;
        }
    }
    Ok(by)
}

/// [`near_terms`] in one segment, from the first [`MAX_TERMS`] it has.
///
/// The walk counts bytes. Terms rank by letters, though, and a letter the
/// tokenizer keeps as it is may have two: `azərbaycan` is one letter from
/// `azerbaycan` and two bytes. So where a walk of more edits may follow,
/// this one finds the terms that one would rank first.
fn near_terms_in(
    seg: &SegmentReader,
    field: Field,
    word: &Misspelt,
    edits: u8,
    cancel: &CancelToken,
) -> tantivy::Result<Vec<(String, u64)>> {
    let mut lev = fuzzy::Lev::new(&word.word, edits).until(cancel);
    if edits < word.edits {
        lev = lev.by_letter();
    }
    let inv = seg.inverted_index(field)?;
    let mut s = inv.terms().search(lev).into_stream()?;
    let mut out = Vec::new();
    let mut read = 0;
    while read < MAX_TERMS
        && let Some((k, info)) = s.next()
    {
        read += 1;
        if let Ok(t) = std::str::from_utf8(k)
            && t != word.word
        {
            out.push((t.to_owned(), u64::from(info.doc_freq)));
        }
    }
    // The walk ends early once the token stops: never read that as the
    // terms there are.
    if cancel.is_stopped() {
        return Err(crate::cancel::interrupted());
    }
    Ok(out)
}

/// What [`best_visible`] finds.
enum Best {
    Is(String),
    /// None of the [`FUZZY_CHECKED`] it looks at will do.
    None,
    /// There were fewer to look at, and none will do: more may follow
    /// among terms further away.
    Fewer,
}

/// The best of `near`, terms near `word` with their documents, that the
/// request may see and that beats the word's `own`.
fn best_visible(cx: &Cx<'_>, word: &str, near: HashMap<String, u64>, own: u64) -> Result<Best> {
    let mut found: Vec<(usize, u64, String)> = near
        .into_iter()
        .filter(|(_, n)| *n > own)
        .map(|(t, n)| (query::edit_distance(word, &t), n, t))
        .collect();
    found.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let enough = found.len() >= FUZZY_CHECKED;
    for (_, _, t) in found.into_iter().take(FUZZY_CHECKED) {
        if !query::is_plain_word(&t) {
            continue;
        }
        let node = Node::Word {
            field: TextField::Any,
            word: t.clone(),
        };
        if cx.count_up_to(vec![(node, 1)])? == [1] {
            return Ok(Best::Is(t));
        }
    }
    Ok(if enough { Best::None } else { Best::Fewer })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FILE_QUERY, append_files, index_with, tripwire};

    /// A suggest count's `file:(…)` clause scans the file index under the
    /// request's token (X-search-files-perf): cancelled partway, the
    /// request fails with `Cancelled` and no set is cached.
    #[test]
    fn a_file_scan_cancelled_partway_stops_suggest_and_caches_nothing() {
        let (index, _) = index_with(10, 1);
        let per = u64::from(crate::cancel::CHECK_EVERY);
        append_files(&index, 1..11, per);
        let cancel = CancelToken::new();
        let (trip, visits) = tripwire(100, &cancel);
        FILE_QUERY.with(|q| *q.borrow_mut() = Some(trip.query));
        let restrict = |n: Node| n;
        let req = Request {
            // The exclusion keeps it on the file index (a bare range is
            // the torrent index's bucket terms, X-search-files-5).
            q: "file:(size:>0 -zzqxnever) knigth",
            pos: None,
            limit: 8,
            shown: Shown {
                adult: true,
                hidden: true,
            },
            restrict: &restrict,
            now: 0,
        };
        assert!(matches!(
            suggest(&index, &req, &cancel),
            Err(Error::Cancelled)
        ));
        let seen = visits.load(std::sync::atomic::Ordering::Relaxed);
        assert!((100..=per as usize).contains(&seen), "{seen} files visited");
        assert_eq!(index.cache_usage().file_set_entries, 0);
        FILE_QUERY.with(|q| q.borrow_mut().take());
    }

    fn field_texts(adult: bool, partial: &str) -> Vec<String> {
        field_names(partial, false, adult, (0, 0))
            .into_iter()
            .map(|s| s.text)
            .collect()
    }

    /// `ad` offers `adult:` only while Adult is shown (§20.9).
    #[test]
    fn the_adult_field_is_offered_only_while_adult_is_shown() {
        assert!(!field_texts(false, "ad").contains(&"adult:".to_owned()));
        assert!(field_texts(false, "adult").is_empty());
        assert!(field_texts(true, "ad").contains(&"adult:".to_owned()));
    }

    fn did_you_mean_for(q: &str, adult: bool) -> Vec<String> {
        let (index, _) = index_with(1, 1);
        let restrict = |n: Node| n;
        let req = Request {
            q,
            pos: None,
            limit: 8,
            shown: Shown {
                adult,
                hidden: false,
            },
            restrict: &restrict,
            now: 0,
        };
        suggest(&index, &req, &CancelToken::new())
            .unwrap()
            .into_iter()
            .filter(|s| s.kind == Kind::DidYouMean)
            .map(|s| s.insert)
            .collect()
    }

    /// A near field name that would write an Adult clause isn't offered
    /// while Adult is hidden; other corrections are.
    #[test]
    fn did_you_mean_writes_no_adult_clause_while_adult_is_hidden() {
        for (q, fixed) in [("adul:vr", "adult:vr"), ("typ:adult", "type:adult")] {
            assert!(did_you_mean_for(q, false).is_empty(), "{q}");
            assert_eq!(did_you_mean_for(q, true), [fixed], "{q}");
        }
        assert_eq!(did_you_mean_for("typ:movie", false), ["type:movie"]);
    }

    /// A misspelt word is corrected, but not in a query with a `/…/`
    /// term, which gets no count-based offers.
    #[test]
    fn a_regex_query_gets_no_count_based_correction() {
        let (index, _) = index_with(50, 1);
        let restrict = |n: Node| n;
        let fixes = |q: &str| -> Vec<String> {
            let req = Request {
                q,
                pos: None,
                limit: 8,
                shown: Shown {
                    adult: false,
                    hidden: false,
                },
                restrict: &restrict,
                now: 0,
            };
            suggest(&index, &req, &CancelToken::new())
                .unwrap()
                .into_iter()
                .filter(|s| s.kind == Kind::DidYouMean)
                .map(|s| s.insert)
                .collect()
        };
        assert!(!fixes("rarr x").is_empty(), "the plain query is corrected");
        assert!(fixes("rarr /x/ x").is_empty());
    }

    /// `title_count` against a live count of `visible` torrents, with
    /// the bound it's counted to.
    fn title_count_with(fst: u32, visible: usize) -> (Option<(u64, bool)>, usize) {
        let bound = live_bound(fst);
        (title_count(fst, visible.min(bound)), bound)
    }

    #[test]
    fn a_title_count_is_exact_up_to_the_live_cap_and_approximate_past_it() {
        // The set has it right: one walk, stopping at its count, exact.
        assert_eq!(title_count_with(12, 12), (Some((12, false)), 12));
        // Hidden or purged since: fewer, exact; none, not offered.
        assert_eq!(title_count_with(12, 5), (Some((5, false)), 12));
        assert_eq!(title_count_with(12, 0), (None, 12));
        // Up to the cap, still counted live.
        let cap = LIVE_CAP as u32;
        assert_eq!(
            title_count_with(cap, LIVE_CAP),
            (Some((LIVE_CAP as u64, false)), LIVE_CAP)
        );
        // Past the cap with fewer live: the live count, exact.
        assert_eq!(title_count_with(5000, 400), (Some((400, false)), LIVE_CAP));
        // Past the cap: the set's count, not walked further, approximate.
        assert_eq!(title_count_with(5000, 4000), (Some((5000, true)), LIVE_CAP));
    }
}
