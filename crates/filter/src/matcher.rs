//! Rules are saved queries (§20.2): this evaluates a parsed query against
//! one torrent in memory, with the search tokenizer's tokens, so a rule
//! matches what the same query would find in search.
//!
//! Semantics follow the index:
//! - text fields are the name, the file paths (a phrase never spans two
//!   files) and the effective and alternative titles;
//! - `file:(…)` needs one file to match every inner clause;
//! - tags, years, seasons, episodes, shares and flags come from the same
//!   enrichment the index stores ([`DocEnrichment`]).
//!
//! Two differences: fuzzy matching here is plain edit distance on the
//! folded tokens, and `size:` is the judged files' own ([`Doc`]).
//!
//! Speed (§20.8): a query is [`compile`]d once, with its words already
//! tokenized and hashed. Before the full match, [`Doc`] checks it
//! against what the torrent has: its token texts, which token follows
//! which, its extensions, sizes and tags. That check says *no* only when
//! the full match must say no, so most rules that can't match cost a few
//! hash lookups. It never says *yes* from a hash, so a token whose hash
//! collides with a word can't make a rule match, or stop one matching.

use std::borrow::Cow;
use std::cell::OnceCell;

use lodestar_classify::{Category, Classification, FileInfo, Record};
use lodestar_search::query::{DateField, NumField, ShareBy, TextField, When};
use lodestar_search::tokenizer::{Tok, TokKind, tokenize};
use lodestar_search::{DocEnrichment, RuleEnrichment};
use lodestar_search::{Node, flag_names};

use crate::core::Item;
use crate::fasttok::{self, Text};
use crate::hash::{IdSet, term_hash};
use crate::prefilter::{self, DocKeys, Gate, NearTerms, RuleList};

/// What the rules can read beyond the core's [`Item`].
#[derive(Debug, Clone, Copy)]
pub struct Facts<'a> {
    pub class: &'a Classification,
    pub size: u64,
    pub piece_len: u64,
    /// `torrents.flags` bits.
    pub flags: i64,
    pub discovered_at: i64,
    /// For relative dates.
    pub now: i64,
}

/// A token text of a query, with its hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Term {
    hash: u64,
    text: Box<str>,
    /// Its [`neutral_key`], when that differs from the text (a compound
    /// form like `dd+`).
    key: Option<Box<str>>,
}

impl Term {
    fn new(text: &str) -> Term {
        let key = neutral_key(text);
        Term {
            hash: term_hash(text),
            key: (*key != *text).then(|| key.into()),
            text: text.into(),
        }
    }

    /// Whether this token is a neutralized word. A torrent's token of the
    /// same text then supplies no evidence, wherever it stands, so the
    /// query token can't be matched.
    fn dead(&self, neutral: &[String]) -> bool {
        let k = self.key.as_deref().unwrap_or(&self.text);
        neutral.iter().any(|n| **n == *k)
    }
}

/// A query ready to evaluate: words tokenized, tags spelled out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Compiled {
    All,
    And(Vec<Compiled>),
    Or(Vec<Compiled>),
    Not(Box<Compiled>),
    Word {
        field: TextField,
        /// Whole and compound forms: any one as a token matches.
        whole: Vec<Term>,
        /// Or the parts in a row.
        parts: Vec<Term>,
        /// What CSX-5 neutralizing compares ([`neutral_folds`]).
        folds: Box<[Box<str>]>,
    },
    Phrase {
        field: TextField,
        parts: Vec<Term>,
        folds: Box<[Box<str>]>,
        /// Its words, as NEAR has them: for a word with a neutralized
        /// part, a whole or compound form stands in ([`phrase_live`]).
        words: Vec<Operand>,
    },
    Near {
        field: TextField,
        words: Vec<Operand>,
        slop: u32,
    },
    Prefix {
        field: TextField,
        prefix: Box<str>,
        /// Its first characters' key ([`prefilter::start_key`]).
        start: Option<u64>,
    },
    Fuzzy {
        field: TextField,
        word: Spelled,
        distance: u8,
    },
    Range {
        field: NumField,
        lo: Option<u64>,
        hi: Option<u64>,
    },
    Ext {
        any: Vec<String>,
    },
    Tag {
        keys: Vec<u64>,
        tags: Vec<String>,
    },
    File(Box<Compiled>),
    /// Dates, flags, hashes and shares, read as they are.
    Leaf(Box<Node>),
}

/// Whether a query that lets a torrent through waits for its whole file
/// list: it reads what only the whole list tells (the size, how many
/// files, the largest, a share of the content), what's worked out from
/// the main files (the type, titles, year, season, quality), or that
/// something isn't in it. What the name, or a listed file, does match
/// doesn't wait: more files never undo it.
pub fn waits_for_files(node: &Node) -> bool {
    waits(node, false)
}

/// Whether a torrent's files could change what `node` answers, either way.
pub fn turns_on_files(node: &Node) -> bool {
    waits(node, false) || waits(node, true)
}

/// Every kind of clause and field is named, so a new one is decided here
/// before it compiles.
fn waits(node: &Node, negated: bool) -> bool {
    use lodestar_search::query::TagKey;
    match node {
        Node::And { of } | Node::Or { of } => of.iter().any(|n| waits(n, negated)),
        Node::Not { of } => waits(of, !negated),
        Node::Word { field, .. }
        | Node::Phrase { field, .. }
        | Node::Near { field, .. }
        | Node::Prefix { field, .. }
        | Node::Fuzzy { field, .. } => match field {
            TextField::Any | TextField::Path => negated,
            TextField::Title => true,
            TextField::Name => false,
        },
        Node::Range { field, .. } => match field {
            NumField::Size
            | NumField::Files
            | NumField::Largest
            | NumField::Piece
            | NumField::Junk
            | NumField::Year
            | NumField::Season
            | NumField::Episode => true,
            // Never known at ingest, whatever the list.
            NumField::Seeders | NumField::Leechers | NumField::Trackers | NumField::Dht => false,
        },
        Node::Share { .. } => true,
        Node::Tag { key, .. } => match key {
            TagKey::Type
            | TagKey::Adult
            | TagKey::Res
            | TagKey::Hdr
            | TagKey::Codec
            | TagKey::Audio
            | TagKey::Lang
            | TagKey::Group
            | TagKey::Resolved => true,
            TagKey::Has => negated,
            // The search index's: refused in a filter query.
            TagKey::Imdb
            | TagKey::Tmdb
            | TagKey::Tvdb
            | TagKey::Anidb
            | TagKey::Anilist
            | TagKey::Mbid
            | TagKey::Olid
            | TagKey::Igdb
            | TagKey::Discogs
            | TagKey::Steam
            | TagKey::Wikidata => negated,
        },
        // A listed file that matches is one the torrent has.
        Node::Ext { .. } | Node::File { .. } => negated,
        // The torrent's own, whatever its files. Flags are named by text,
        // so one this doesn't know waits. `partial:` asks about the list
        // itself, so it's answered as the torrent is now.
        Node::Flag { name, .. } => !matches!(
            name.as_str(),
            "private" | "v2" | "hybrid" | "imported" | "backfill" | "files_partial" | "ambiguous"
        ),
        Node::Date { field, .. } => match field {
            DateField::Discovered | DateField::Seen => false,
        },
        Node::All | Node::TimeOfDay { .. } | Node::Hash { .. } => false,
        // The search index's too, and what only the server builds.
        Node::Sig { .. }
        | Node::Verified { .. }
        | Node::Source { .. }
        | Node::Network { .. }
        | Node::Regex { .. }
        | Node::IdAtMost { .. } => negated,
    }
}

impl Compiled {
    /// Whether matching it reads the enrichment's tags (`type:`,
    /// `adult:`, `res:` …): the only part of a torrent that reads
    /// differently as Adult ([`Doc::as_adult`]).
    pub(crate) fn reads_tags(&self) -> bool {
        match self {
            Compiled::Tag { .. } => true,
            Compiled::And(v) | Compiled::Or(v) => v.iter().any(Compiled::reads_tags),
            Compiled::Not(c) | Compiled::File(c) => c.reads_tags(),
            _ => false,
        }
    }
}

/// A word inside NEAR: its parts in a row (a phrase), or one token of
/// its whole text (`webdl` for `web-dl`), as a word matches (§16).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Operand {
    parts: Vec<Term>,
    whole: Vec<Term>,
    folds: Box<[Box<str>]>,
}

/// A NEAR word's parts, and the compound or whole forms that cover all
/// of them (not a compound of only some, like `webdl` in `web-dl.x264`).
/// No parts, no forms: such a word matches nothing.
pub(crate) fn near_operand(word: &str) -> (Vec<String>, Vec<String>) {
    let q = tokenize(word);
    let parts: Vec<&Tok> = q.iter().filter(|t| t.kind == TokKind::Part).collect();
    let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
        return (Vec::new(), Vec::new());
    };
    let whole = q
        .iter()
        .filter(|t| t.kind != TokKind::Part && t.from <= first.from && t.to >= last.to);
    (
        parts.iter().map(|t| t.text.clone()).collect(),
        whole.map(|t| t.text.clone()).collect(),
    )
}

/// A word for fuzzy matching, with what rules most tokens out before an
/// edit distance: its length and the characters it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Spelled {
    pub(crate) chars: Vec<char>,
    pub(crate) has: u64,
}

impl Spelled {
    fn new(text: &str) -> Spelled {
        Spelled {
            chars: text.chars().collect(),
            has: prefilter::char_set(text),
        }
    }

    /// Whether `text` is within `distance` edits.
    fn near(&self, text: &str, distance: u8) -> bool {
        self.near_counted(
            text,
            text.chars().count(),
            prefilter::char_set(text),
            distance,
        )
    }

    /// [`Spelled::near`] for a text of `chars` characters with these
    /// characters present ([`prefilter::char_set`]). Each edit changes
    /// the length by at most one and the characters present by at most
    /// two (one gone, one new; folding characters onto shared bits only
    /// merges them), so texts further off on either count are ruled out
    /// without computing the distance.
    #[inline]
    fn near_counted(&self, text: &str, chars: usize, has: u64, distance: u8) -> bool {
        let d = usize::from(distance);
        chars.abs_diff(self.chars.len()) <= d
            && (has ^ self.has).count_ones() as usize <= 2 * d
            && within_edits(text, &self.chars, d)
    }
}

/// Every token text of a query word, joined.
fn folded(s: &str) -> String {
    tokenize(s)
        .into_iter()
        .map(|t| t.text)
        .collect::<Vec<_>>()
        .join("")
}

/// What CSX-5 *Neutralize term* compares: a text's parts, joined, so
/// every spelling of a word compares alike (`web-dl`, `web.dl` and
/// `webdl` are all `webdl`; `x265` is `x265`).
pub(crate) fn neutral_key(text: &str) -> String {
    let mut out = String::new();
    for t in tokenize(text) {
        if t.kind == TokKind::Part {
            out.push_str(&t.text);
        }
    }
    out
}

/// The most parts in a row [`neutral_folds`] reads as one word: a
/// Neutralize term is one word, so a run of more can't be one.
const NEUTRAL_RUN: usize = 8;

/// The [`neutral_key`]s CSX-5 *Neutralize term* compares for the runs of
/// two or more parts in a query word, phrase or NEAR word with no space
/// between them (`x265`, `web-dl` and `web.dl` in `web-dl.x264` or
/// `web.dl`), beside its single tokens ([`Term::dead`]). A neutralized
/// word among them supplies no evidence, so the clause that needs it is
/// false (§20.6). A torrent's word of several parts carries them as its
/// own tokens too, so its parts match a query's in a row: this is where a
/// neutralized `x265` is caught. A phrase as a whole is never one word:
/// `"amber beacon"` isn't `amberbeacon`.
pub(crate) fn neutral_folds(text: &str) -> Box<[Box<str>]> {
    let parts: Vec<Tok> = tokenize(text)
        .into_iter()
        .filter(|t| t.kind == TokKind::Part)
        .collect();
    let mut out: Vec<Box<str>> = Vec::new();
    for i in 0..parts.len() {
        let mut key = parts[i].text.clone();
        for j in i + 1..parts.len().min(i + NEUTRAL_RUN) {
            // Overlapping parts (CJK pairs) have nothing between them.
            let gap = parts[j - 1].to.min(parts[j].from)..parts[j].from;
            if text
                .get(gap)
                .is_none_or(|b| b.chars().any(char::is_whitespace))
            {
                break;
            }
            key.push_str(&parts[j].text);
            if !out.iter().any(|o| **o == *key) {
                out.push(key.as_str().into());
            }
        }
    }
    out.into()
}

/// A word's forms with the neutralized ones gone (§20.6): its whole and
/// compound forms that aren't neutralized words, and its parts in a row
/// unless one of them is. A torrent's token that is a neutralized word
/// supplies no evidence, and a query token only ever matches a token of
/// the same text, so this matches as if those tokens weren't there.
fn live<'q>(
    whole: &'q [Term],
    parts: &'q [Term],
    neutral: &[String],
) -> (Cow<'q, [Term]>, &'q [Term]) {
    if neutral.is_empty() {
        return (Cow::Borrowed(whole), parts);
    }
    let parts = if parts.iter().any(|p| p.dead(neutral)) {
        &[][..]
    } else {
        parts
    };
    let whole = if whole.iter().any(|w| w.dead(neutral)) {
        Cow::Owned(whole.iter().filter(|w| !w.dead(neutral)).cloned().collect())
    } else {
        Cow::Borrowed(whole)
    };
    (whole, parts)
}

/// NEAR words with their neutralized forms gone, as [`live`].
fn live_near<'q>(words: &'q [Operand], neutral: &[String]) -> Cow<'q, [Operand]> {
    let dead = |w: &Operand| w.parts.iter().chain(&w.whole).any(|t| t.dead(neutral));
    if neutral.is_empty() || !words.iter().any(dead) {
        return Cow::Borrowed(words);
    }
    Cow::Owned(
        words
            .iter()
            .map(|w| {
                let (whole, parts) = live(&w.whole, &w.parts, neutral);
                Operand {
                    parts: parts.to_vec(),
                    whole: whole.into_owned(),
                    folds: w.folds.clone(),
                }
            })
            .collect(),
    )
}

/// Whether one of a clause's [`neutral_folds`] is a neutralized word.
#[inline]
pub(crate) fn neutralized(folds: &[Box<str>], neutral: &[String]) -> bool {
    !neutral.is_empty() && folds.iter().any(|f| neutral.iter().any(|n| **n == **f))
}

/// Whether a token a prefix or fuzzy word matched is a neutralized word:
/// it's no evidence either. Only asked once the token has matched. A
/// token of lowercase letters or of digits is one part, its own key, so
/// it's compared as it is.
pub(crate) fn neutral_token(text: &str, neutral: &[String]) -> bool {
    if neutral.is_empty() {
        return false;
    }
    let b = text.as_bytes();
    if b.iter().all(u8::is_ascii_lowercase) || b.iter().all(u8::is_ascii_digit) {
        neutral.iter().any(|n| n == text)
    } else {
        neutral.contains(&neutral_key(text))
    }
}

/// A phrase when some word of it has a neutralized part: that word
/// matches where a live whole or compound form of it stands, over the
/// torrent's own parts in a row (`"x265 beacon"` with `x` neutralized
/// matches "x265 Beacon", not "x 265 Beacon"). The other words match
/// their parts in a row, as in [`sequence`]. Neutralizing only takes
/// matches away: every match here is one without it too.
fn phrase_live(field: &Text, words: &[Operand], neutral: &[String]) -> bool {
    let Some(head) = words.first().and_then(|w| w.parts.first()) else {
        return false;
    };
    let at = |w: &Operand, p: u32| {
        w.parts
            .iter()
            .zip(0..)
            .all(|(x, i)| field.at(p + i).any(|t| field.is(t, x.hash, &x.text)))
            && (!w.parts.iter().any(|x| x.dead(neutral))
                || w.whole
                    .iter()
                    .any(|x| !x.dead(neutral) && field.at(p).any(|t| field.is(t, x.hash, &x.text))))
    };
    crate::work::tick(field.toks.len());
    field
        .toks
        .iter()
        .filter(|t| field.is(t, head.hash, &head.text))
        .any(|start| {
            let mut p = start.position;
            words.iter().all(|w| {
                let ok = at(w, p);
                p += w.parts.len() as u32;
                ok
            })
        })
}

/// A word of a NEAR or phrase, compiled.
fn near_word(w: &str) -> Operand {
    let (parts, whole) = near_operand(w);
    Operand {
        parts: parts.iter().map(|t| Term::new(t)).collect(),
        whole: whole.iter().map(|t| Term::new(t)).collect(),
        folds: neutral_folds(w),
    }
}

/// Compiles a parsed query.
pub(crate) fn compile(node: &Node) -> Compiled {
    let terms = |toks: &mut dyn Iterator<Item = String>| toks.map(|t| Term::new(&t)).collect();
    match node {
        Node::All => Compiled::All,
        Node::And { of } => {
            // Clauses that read no text first: they're cheapest to check,
            // and an AND is the same in any order.
            let mut of: Vec<Compiled> = of.iter().map(compile).collect();
            of.sort_by_key(|c| {
                !matches!(
                    c,
                    Compiled::Range { .. }
                        | Compiled::Ext { .. }
                        | Compiled::Tag { .. }
                        | Compiled::Leaf(_)
                )
            });
            Compiled::And(of)
        }
        Node::Or { of } => Compiled::Or(of.iter().map(compile).collect()),
        Node::Not { of } => Compiled::Not(Box::new(compile(of))),
        Node::Word { field, word } => {
            let q = tokenize(word);
            Compiled::Word {
                field: *field,
                whole: terms(
                    &mut q
                        .iter()
                        .filter(|t| t.kind != TokKind::Part)
                        .map(|t| t.text.clone()),
                ),
                parts: terms(
                    &mut q
                        .iter()
                        .filter(|t| t.kind == TokKind::Part)
                        .map(|t| t.text.clone()),
                ),
                folds: neutral_folds(word),
            }
        }
        Node::Phrase { field, text } => Compiled::Phrase {
            field: *field,
            parts: terms(
                &mut tokenize(text)
                    .into_iter()
                    .filter(|t| t.kind == TokKind::Part)
                    .map(|t| t.text),
            ),
            folds: neutral_folds(text),
            words: text
                .split_whitespace()
                .map(near_word)
                .filter(|w| !w.parts.is_empty())
                .collect(),
        },
        Node::Near { field, words, slop } => Compiled::Near {
            field: *field,
            words: words.iter().map(|w| near_word(w)).collect(),
            slop: *slop,
        },
        Node::Prefix { field, prefix } => {
            let prefix = folded(prefix);
            Compiled::Prefix {
                field: *field,
                start: prefilter::start_key(&prefix),
                prefix: prefix.into(),
            }
        }
        Node::Fuzzy {
            field,
            word,
            distance,
        } => Compiled::Fuzzy {
            field: *field,
            word: Spelled::new(&folded(word)),
            distance: *distance,
        },
        Node::Range { field, lo, hi } => Compiled::Range {
            field: *field,
            lo: *lo,
            hi: *hi,
        },
        Node::Ext { any } => Compiled::Ext { any: any.clone() },
        Node::Tag { key, any } => {
            let tags: Vec<String> = any
                .iter()
                .map(|v| format!("{}:{v}", key.as_str()))
                .collect();
            Compiled::Tag {
                keys: tags.iter().map(|t| prefilter::tag_key(t)).collect(),
                tags,
            }
        }
        Node::File { of } => Compiled::File(Box::new(compile(of))),
        Node::Date { .. }
        | Node::Flag { .. }
        | Node::Hash { .. }
        | Node::Share { .. }
        | Node::TimeOfDay { .. }
        | Node::Verified { .. }
        | Node::Source { .. }
        | Node::Network { .. }
        | Node::Sig { .. }
        | Node::IdAtMost { .. }
        | Node::Regex { .. } => Compiled::Leaf(Box::new(node.clone())),
    }
}

/// Each NEAR in `q`, as the hashes of each word's tokens and its span
/// (words plus slop), whatever field it reads.
pub(crate) fn near_words(q: &Compiled, f: &mut dyn FnMut(Vec<Vec<u64>>, u32)) {
    match q {
        Compiled::And(of) | Compiled::Or(of) => of.iter().for_each(|c| near_words(c, f)),
        Compiled::Not(of) | Compiled::File(of) => near_words(of, f),
        Compiled::Near { words, slop, .. } => {
            let hashes = words
                .iter()
                .map(|w| w.parts.iter().chain(&w.whole).map(|t| t.hash).collect())
                .collect();
            f(hashes, words.len() as u32 + slop);
        }
        _ => {}
    }
}

/// A [`Gate`] of a compiled query: a clause every match needs, which the
/// cheap check answers *no* for when the gate isn't passed
/// ([`Doc::passes`]). Inside `file:(…)` (`in_file`) every text field is
/// keyed, and a size is a file's.
pub(crate) fn gate(q: &Compiled, clauses: &mut prefilter::Clauses) -> Gate {
    gate_in(q, false, clauses)
}

fn gate_in(q: &Compiled, in_file: bool, clauses: &mut prefilter::Clauses) -> Gate {
    let keyed = |field: &TextField| in_file || *field != TextField::Title;
    let bounds = |lo: &Option<u64>, hi: &Option<u64>| (lo.unwrap_or(0), hi.unwrap_or(u64::MAX));
    let mut clause = |c: &Compiled| clauses.add(c);
    match q {
        // Every clause of an AND is needed.
        Compiled::And(of) => of
            .iter()
            .fold(Gate::None, |g, c| g.better(gate_in(c, in_file, clauses))),
        Compiled::File(of) => gate_in(of, true, clauses),
        Compiled::Range {
            field: NumField::Size,
            lo,
            hi,
        } => {
            let (lo, hi) = bounds(lo, hi);
            if in_file {
                Gate::FileSize(lo, hi)
            } else {
                Gate::Size(lo, hi)
            }
        }
        Compiled::Tag { keys, .. } if keys.len() == 1 => Gate::Tag(keys[0]),
        Compiled::Phrase { field, parts, .. } if keyed(field) && parts.len() >= 2 => {
            Gate::Pair(parts[0].hash, parts[1].hash)
        }
        // A negated word anywhere, read as [`Doc::word_anywhere`] reads it.
        Compiled::Not(of)
            if !in_file
                && matches!(
                    **of,
                    Compiled::Word {
                        field: TextField::Any,
                        ..
                    }
                ) =>
        {
            Gate::Lacks(clause(of))
        }
        Compiled::Prefix {
            field,
            start: Some(_),
            ..
        } if keyed(field) => Gate::Prefix(clause(q)),
        Compiled::Fuzzy { field, word, .. } if keyed(field) && !word.chars.is_empty() => {
            Gate::Fuzzy(clause(q))
        }
        Compiled::Near { field, .. } if keyed(field) => Gate::Near(clause(q)),
        Compiled::Word {
            field: TextField::Title,
            ..
        } if !in_file => Gate::Title(clause(q)),
        _ => Gate::None,
    }
}

/// [`compile`], remembered: *Always allow*, CSX-5 scopes and exceptions
/// are evaluated for every torrent, and compiling tokenizes. Remembered
/// by the query's address, and used only while the query there is still
/// equal to the one compiled, so an address reused for another query
/// compiles afresh.
fn compiled(node: &Node) -> std::rc::Rc<Compiled> {
    use std::collections::HashMap;
    use std::rc::Rc;
    thread_local! {
        static SEEN: std::cell::RefCell<HashMap<usize, (Node, Rc<Compiled>)>> =
            Default::default();
    }
    let at = node as *const Node as usize;
    SEEN.with(|seen| {
        let mut seen = seen.borrow_mut();
        if let Some((n, c)) = seen.get(&at)
            && n == node
        {
            return c.clone();
        }
        if seen.len() >= 4096 {
            seen.clear();
        }
        let c = Rc::new(compile(node));
        seen.insert(at, (node.clone(), c.clone()));
        c
    })
}

/// What the cheap check knows: *no* and *yes* are certain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tri {
    No,
    Maybe,
    Yes,
}

impl Tri {
    fn of(b: bool) -> Tri {
        if b { Tri::Yes } else { Tri::No }
    }
}

/// Which reading of the name and paths a pass judges, where they hold a
/// character the matching once read as a word break
/// ([`crate::normalize::Tokenizer::splitting`]): the invisible characters
/// #381 newly ignores and the visible format marks
/// (docs/decisions/2026-11-02-F-visible-format-two-readings.md).
/// Elsewhere both are the same.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Reading {
    /// The characters ignored: how text reads now.
    #[default]
    Joined,
    /// The characters as word breaks: how text read before.
    Before,
}

/// A torrent prepared for many rule evaluations: tokens and enrichment
/// are computed once, on first use.
pub struct Doc<'a> {
    pub item: &'a Item<'a>,
    pub facts: Option<&'a Facts<'a>>,
    /// What's read from the name and paths alone, its own or the reading
    /// as found's ([`Doc::as_adult`]).
    texts: Texts<'a>,
    titles: OnceCell<Vec<Text>>,
    enrichment: OnceCell<Option<RuleEnrichment>>,
    /// The Adult reading's: the reading as found's enrichment, with its
    /// own tags ([`Doc::as_adult`]).
    adult: Option<AdultTags<'a>>,
    /// The rule set's NEAR terms, whose nearness the keys record.
    near: Option<&'a std::sync::Arc<NearTerms>>,
    tag_keys: OnceCell<IdSet>,
    /// A date or time of day was read ([`Doc::read_time`]).
    read_time: std::cell::Cell<bool>,
    /// The core's Adult lookup, shared by both readings and the Adult
    /// reading ([`Doc::as_adult`]): the same name and files.
    adult_lookup: Lookup<'a>,
}

/// A [`Doc`]'s Adult lookup: its own, or the reading as found's.
enum Lookup<'a> {
    Own(crate::core::AdultLookup),
    Shared(&'a crate::core::AdultLookup),
}

/// The core's read of a torrent: its texts in tokens, whether each path
/// reads alike with its segments apart, and what the meter found (whether
/// it passed the core's budget, whether a text holds a character the
/// earlier reading reads as a word break).
type NormalizedRead = (
    crate::normalize::Blocks,
    Vec<bool>,
    crate::normalize::Metered,
);

/// The earlier reading of a torrent ([`Doc::split_read`]): its texts in
/// tokens, and whether one of them stops short (past the budget or at the
/// token cap), so the torrent is too large to judge.
type SplitRead = (crate::normalize::Blocks, bool);

/// The texts, each kept only with room for it ([`crate::memory::take`]).
fn keep_texts(texts: impl Iterator<Item = Text>) -> Vec<Text> {
    let mut kept = Vec::new();
    for t in texts {
        if !crate::memory::take(t.bytes()) || !crate::memory::room_for_one(&mut kept) {
            break;
        }
        kept.push(t);
    }
    kept
}

/// File paths your rules and the packs read per torrent. The core reads
/// every file of a torrent within its budget ([`crate::MAX_FILES`]).
pub const MATCH_FILES: usize = 1_000;

/// The most files [`Doc::read_whole`] sizes its buffers for before it
/// reads: a typical torrent's, so its read seldom grows them.
const RESERVE_FILES: usize = 256;

/// The parts of a [`Doc`] read from the name and paths alone, the same
/// in every reading of the classification: the Adult reading of a
/// torrent shares the reading as found's ([`Doc::as_adult`]).
#[derive(Default)]
struct TextCaches {
    name: OnceCell<Text>,
    /// Each file's whole path.
    files: OnceCell<Vec<Text>>,
    /// Each file's own name.
    file_names: OnceCell<Vec<Text>>,
    /// The name and each path in the core's tokens, for keyword entries:
    /// with whether each path reads the same with its segments apart, and
    /// whether the read passed the core's budget.
    normalized: OnceCell<NormalizedRead>,
    /// The same in the earlier reading, where characters once read as
    /// word breaks are ([`crate::normalize::Tokenizer::splitting`]), if
    /// it differs, with whether that read passed the budget or a text
    /// may reach the token cap read either way ([`Doc::too_large`]).
    normalized_split: OnceCell<Option<SplitRead>>,
    keys: OnceCell<DocKeys>,
    exts: OnceCell<Vec<lodestar_classify::ext::Ext>>,
    content: OnceCell<Content>,
}

enum Texts<'a> {
    Own(Box<TextCaches>),
    Shared(&'a TextCaches),
}

/// A torrent's tags read as Adult, from its tags as found (`rest`):
/// [`RuleEnrichment::new`] writes the content type first and then the
/// adult kind, and nothing else in it reads the classification
/// differently as Adult ([`Classification::as_adult`]).
struct AdultTags<'a> {
    /// The reading as found's enrichment, every field of it but the tags
    /// the Adult reading's too.
    found: &'a DocEnrichment,
    /// `type:adult`, then the adult kind where the reading as found had
    /// none, then the rest of its tags.
    first: String,
    kind: Option<String>,
    rest: &'a [String],
}

impl AdultTags<'_> {
    fn iter(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.first)
            .chain(self.kind.as_ref())
            .chain(self.rest)
    }
}

/// The content files' count, total size and largest size, and the
/// smallest and largest of the sizes `file:(…)` reads.
#[derive(Debug, Default)]
struct Content {
    count: u64,
    bytes: u64,
    largest: Option<u64>,
    file_sizes: (u64, u64),
}

impl std::fmt::Debug for Doc<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Doc")
            .field("name", &self.item.name)
            .finish_non_exhaustive()
    }
}

impl<'a> Doc<'a> {
    pub fn new(item: &'a Item<'a>, facts: Option<&'a Facts<'a>>) -> Doc<'a> {
        Doc {
            item,
            facts,
            texts: Texts::Own(Box::default()),
            titles: OnceCell::new(),
            enrichment: OnceCell::new(),
            adult: None,
            near: None,
            tag_keys: OnceCell::new(),
            read_time: std::cell::Cell::new(false),
            adult_lookup: Lookup::Own(Default::default()),
        }
    }

    /// The same torrent for another judgment: what was read from the name
    /// and paths is shared, and the Adult lookup, whose cost depends on the
    /// entries, is its own.
    pub(crate) fn again<'b>(&'b self) -> Doc<'b>
    where
        'a: 'b,
    {
        Doc {
            texts: Texts::Shared(self.texts()),
            near: self.near,
            ..Doc::new(self.item, self.facts)
        }
    }

    /// The core's Adult lookup for this torrent ([`crate::core::AdultLookup`]).
    pub(crate) fn adult_lookup(&self) -> &crate::core::AdultLookup {
        match &self.adult_lookup {
            Lookup::Own(l) => l,
            Lookup::Shared(l) => l,
        }
    }

    /// The same torrent read as Adult (`item` and `facts` this one's, with
    /// the content type Adult and the classification
    /// [`Classification::as_adult`]), sharing everything read from the
    /// name and paths: they're the same text. Only the enrichment's tags
    /// read the classification differently ([`adult_enrichment`]), so
    /// they're this reading's own.
    pub(crate) fn as_adult<'b>(
        &'b self,
        item: &'b Item<'b>,
        facts: Option<&'b Facts<'b>>,
    ) -> Doc<'b>
    where
        'a: 'b,
    {
        debug_assert!(
            item.name == self.item.name
                && std::ptr::eq(item.files, self.item.files)
                && item.hashes == self.item.hashes,
            "the Adult reading of another torrent"
        );
        let enrichment = OnceCell::new();
        let tag_keys = OnceCell::new();
        let adult = match (self.enrichment(), self.facts, facts) {
            (Some(e), Some(found), Some(adult)) => {
                adult_tags(e, found.class, adult.class, self.tag_keys())
            }
            _ => None,
        };
        match adult {
            Some((tags, keys)) => {
                let _ = tag_keys.set(keys);
                Some(tags)
            }
            None => {
                let _ = enrichment.set(facts.map(|f| {
                    RuleEnrichment::new(&Record::new(f.class), Some(&f.class.composition))
                }));
                None
            }
        }
        .map_or_else(
            || Doc {
                item,
                facts,
                texts: Texts::Shared(self.texts()),
                titles: OnceCell::new(),
                enrichment,
                adult: None,
                near: self.near,
                tag_keys: OnceCell::new(),
                read_time: std::cell::Cell::new(false),
                adult_lookup: Lookup::Shared(self.adult_lookup()),
            },
            |tags| Doc {
                item,
                facts,
                texts: Texts::Shared(self.texts()),
                titles: OnceCell::new(),
                enrichment: OnceCell::new(),
                adult: Some(tags),
                near: self.near,
                tag_keys,
                read_time: std::cell::Cell::new(false),
                adult_lookup: Lookup::Shared(self.adult_lookup()),
            },
        )
    }

    fn texts(&self) -> &TextCaches {
        match &self.texts {
            Texts::Own(t) => t,
            Texts::Shared(t) => t,
        }
    }

    /// Whether a rule read a date or a time of day here: the only places a
    /// judgment reads `discovered_at` or `now` from the facts.
    pub(crate) fn read_time(&self) -> bool {
        self.read_time.get()
    }

    /// Notes that a reading of the same torrent read a date or a time of
    /// day ([`Doc::as_adult`]'s).
    pub(crate) fn note_read_time(&self) {
        self.read_time.set(true);
    }

    fn keys(&self) -> &DocKeys {
        self.texts()
            .keys
            .get_or_init(|| DocKeys::with_near(self.item.name, self.item.files, self.near))
    }

    pub(crate) fn tag_keys(&self) -> &IdSet {
        self.tag_keys.get_or_init(|| match self.facts {
            Some(f) => prefilter::class_tag_keys(f.class),
            None => IdSet::default(),
        })
    }

    /// Whether the torrent has the tag `t` (`res:1080p`).
    fn has_tag(&self, t: &str) -> bool {
        match &self.adult {
            Some(a) => a.iter().any(|x| x == t),
            None => self
                .enrichment()
                .is_some_and(|e| e.tags.iter().any(|x| x == t)),
        }
    }

    fn has_key(&self, t: &Term) -> bool {
        self.keys().has_text(t.hash)
    }

    /// The keys record how close `near`'s terms come (a rule set's NEAR
    /// words, [`RuleList::near_terms`]). Before the keys are built.
    pub(crate) fn with_near(mut self, near: Option<&'a std::sync::Arc<NearTerms>>) -> Doc<'a> {
        self.near = near;
        self
    }

    /// The positions of your rules that could match, in order.
    /// `neutral` words never count (CSX-5 *Neutralize term*).
    pub(crate) fn candidates(&self, rules: &RuleList, neutral: &[String]) -> Vec<u32> {
        if rules.is_empty() {
            return Vec::new();
        }
        rules.candidates(self.keys(), &|| self.tag_keys(), |g, clauses| {
            self.passes(g, clauses, neutral)
        })
    }

    /// [`Doc::candidates`] here and in the Adult reading of the same
    /// torrent, whose tags are `adult_tags` ([`Doc::as_adult`]), in one
    /// walk ([`RuleList::candidates_pair`]).
    pub(crate) fn candidates_pair(
        &self,
        rules: &RuleList,
        neutral: &[String],
        adult_tags: &IdSet,
    ) -> (Vec<u32>, Vec<u32>) {
        rules.candidates_pair(self.keys(), (self.tag_keys(), adult_tags), |g, clauses| {
            self.passes(g, clauses, neutral)
        })
    }

    /// Whether the cheap check would let a clause with this [`gate`]
    /// through.
    pub(crate) fn passes(&self, g: Gate, clauses: &[Compiled], neutral: &[String]) -> bool {
        match g {
            Gate::None => true,
            Gate::Size(lo, hi) => (lo..=hi).contains(&self.total_size()),
            // The sizes `file:(…)` reads lie between these: the cheap
            // check's first test.
            Gate::FileSize(lo, hi) => {
                let (min, max) = self.content().file_sizes;
                lo <= max && hi >= min
            }
            Gate::Tag(k) => self.tag_keys().contains(&k),
            Gate::Pair(a, b) => self.keys().could_follow(a, b),
            Gate::Lacks(i) => match &clauses[i as usize] {
                Compiled::Word {
                    whole,
                    parts,
                    folds,
                    ..
                } => {
                    let (whole, parts) = live(whole, parts, neutral);
                    neutralized(folds, neutral) || self.word_anywhere(&whole, parts) != Some(true)
                }
                _ => true,
            },
            // Every text a prefix or fuzzy word reads is among the
            // distinct token texts, except titles, which aren't gated.
            Gate::Prefix(i) => match &clauses[i as usize] {
                Compiled::Prefix {
                    prefix,
                    start: Some(k),
                    ..
                } => {
                    let keys = self.keys();
                    !prefix.is_empty() && keys.could_start(*k) && keys.has_prefix(prefix, *k)
                }
                _ => true,
            },
            Gate::Near(i) => match &clauses[i as usize] {
                Compiled::Near { words, slop, .. } => {
                    words.iter().all(|w| self.could_have(&w.whole, &w.parts))
                        && !self.never_near(words, words.len() as u32 + slop)
                }
                _ => true,
            },
            Gate::Title(i) => match &clauses[i as usize] {
                Compiled::Word {
                    whole,
                    parts,
                    folds,
                    ..
                } => {
                    !neutralized(folds, neutral)
                        && self.titles().iter().any(|t| has_word(t, whole, parts))
                }
                _ => true,
            },
            Gate::Fuzzy(i) => match &clauses[i as usize] {
                Compiled::Fuzzy { word, distance, .. } => {
                    self.keys()
                        .could_be_near(&word.chars, word.has, usize::from(*distance))
                }
                _ => true,
            },
        }
    }

    fn name(&self) -> &Text {
        self.texts()
            .name
            .get_or_init(|| fasttok::tokens(self.item.name))
    }

    fn files(&self) -> &[Text] {
        self.texts().files.get_or_init(|| {
            let files = self.item.files.iter().take(crate::MATCH_FILES);
            keep_texts(files.map(|f| fasttok::tokens(&f.path.join("/"))))
        })
    }

    fn file_names(&self) -> &[Text] {
        self.texts().file_names.get_or_init(|| {
            let files = self.item.files.iter().take(crate::MATCH_FILES);
            keep_texts(files.map(|f| fasttok::tokens(f.name())))
        })
    }

    /// The name and every path in the core's tokens, read once and
    /// metered against the core's budget ([`crate::normalize::read_whole`]).
    fn read_whole(&self) -> &NormalizedRead {
        self.texts().normalized.get_or_init(|| {
            // Sized for a typical torrent, never more: past that they
            // grow with what the read keeps, so what's held follows the
            // text read, not how many files the torrent lists.
            let files = self.item.files.len().min(RESERVE_FILES);
            // With what a short text asks for before it's read, so a small
            // torrent's fit in the one block.
            let tokens = 32 + files * 24 + crate::normalize::most_tokens(64);
            let mut texts = crate::normalize::Blocks::sized(tokens, files + 1);
            let mut apart = Vec::with_capacity(files);
            let metered = crate::normalize::read_whole(
                self.item.name,
                self.item.files.iter().map(|f| &f.path[..]),
                &mut texts,
                &mut apart,
            );
            (texts, apart, metered)
        })
    }

    /// Whether the core can't read the torrent within its budget: it's
    /// too large to judge (CS-0a). Reads it to find out, once.
    pub(crate) fn too_large(&self) -> bool {
        // The engine checks the floor first, which reads the cheap check
        // before reading (`Core::floor_hit`); the read counts its own.
        self.read_whole().2.work.is_none() || self.split_over()
    }

    /// The name, then each path, in the core's tokens.
    pub(crate) fn normalized(&self) -> impl Iterator<Item = &[crate::normalize::Token]> {
        self.read_whole().0.iter()
    }

    /// Whether the name or a path reads differently in the two
    /// [`Reading`]s.
    pub(crate) fn reads_twice(&self) -> bool {
        self.normalized_split().is_some()
    }

    /// [`Doc::normalized`] in the earlier reading, if the name or a path
    /// reads differently there; `None` when both readings are the same.
    pub(crate) fn normalized_split(
        &self,
    ) -> Option<impl Iterator<Item = &[crate::normalize::Token]>> {
        Some(self.split_read()?.0.iter())
    }

    /// Whether the earlier reading passes the budget, or a text of it
    /// reaches the token cap here or as the core reads it (segments
    /// apart, which can end a spelled-out run at each `/`, a token more
    /// per segment).
    fn split_over(&self) -> bool {
        self.split_read().is_some_and(|r| r.1)
    }

    fn split_read(&self) -> Option<&SplitRead> {
        self.texts()
            .normalized_split
            .get_or_init(|| {
                // The joined read noted whether a text holds such a
                // character, so nothing is scanned again.
                let joined = &self.read_whole().2;
                if !joined.marks || joined.work.is_none() {
                    return None;
                }
                let mut texts = crate::normalize::Blocks::default();
                let metered = crate::normalize::read_split(
                    self.item.name,
                    self.item.files.iter().map(|f| &f.path[..]),
                    &mut texts,
                );
                let cap = crate::normalize::MAX_TOKENS;
                let over = {
                    let mut each = texts.iter().map(<[_]>::len);
                    metered.work.is_none()
                        || each.next().is_none_or(|name| name >= cap)
                        || each
                            .zip(self.item.files)
                            .any(|(path, f)| path + f.path.len() >= cap)
                };
                Some((texts, over))
            })
            .as_ref()
    }

    /// The name and paths in the core's tokens, if keyword entries have
    /// read them already, for the core to reuse.
    pub(crate) fn read(&self) -> Option<crate::normalize::Read<'_>> {
        self.texts()
            .normalized
            .get()
            .map(|(texts, apart, metered)| crate::normalize::Read {
                texts,
                apart,
                over: metered.work.is_none(),
                work: metered.work.unwrap_or(0),
                marks: metered.marks,
            })
    }

    /// The enrichment, for the fields read from it: not `tags`, which only
    /// [`Doc::has_tag`] reads, since the Adult reading's are its own, nor
    /// `titles` ([`Doc::titles`]) or the title identity, which it lacks.
    fn enrichment(&self) -> Option<&DocEnrichment> {
        if let Some(a) = &self.adult {
            return Some(a.found);
        }
        self.enrichment
            .get_or_init(|| {
                let f = self.facts?;
                Some(RuleEnrichment::new(
                    &Record::new(f.class),
                    Some(&f.class.composition),
                ))
            })
            .as_deref()
    }

    fn titles(&self) -> &[Text] {
        self.titles.get_or_init(|| {
            // The same whether the torrent is read as Adult or not.
            self.facts
                .map(|f| lodestar_search::class_titles(f.class))
                .map(|titles| titles.map(fasttok::tokens).collect())
                .unwrap_or_default()
        })
    }

    /// Whether a word could be here: one of its whole or compound forms,
    /// or all its parts, each able to follow the one before.
    fn could_have(&self, whole: &[Term], parts: &[Term]) -> bool {
        whole.iter().any(|t| self.has_key(t))
            || (!parts.is_empty()
                && parts.iter().all(|t| self.has_key(t))
                && self.could_follow(parts))
    }

    /// Whether some word never comes within `span - 1` positions of the
    /// first in any text, by the nearness the keys recorded: a NEAR's
    /// places within its window have a token of each that close (two
    /// ends `gap` apart, or a shared position). Only for words all of
    /// whose tokens were recorded, within the recorded window.
    fn never_near(&self, words: &[Operand], span: u32) -> bool {
        let Some(near) = self.keys().nearness() else {
            return false;
        };
        fn terms(w: &Operand) -> impl Iterator<Item = u64> + '_ {
            w.parts.iter().chain(&w.whole).map(|t| t.hash)
        }
        let Some((first, rest)) = words.split_first() else {
            return false;
        };
        if span == 0
            || span - 1 > near.window()
            || !words.iter().all(|w| terms(w).all(|h| near.covers(h)))
        {
            return false;
        }
        rest.iter()
            .any(|w| !terms(first).any(|x| terms(w).any(|y| near.within(x, y, span - 1))))
    }

    /// Whether these parts could follow one another somewhere.
    fn could_follow(&self, parts: &[Term]) -> bool {
        parts.len() < 2
            || parts
                .windows(2)
                .all(|w| self.keys().could_follow(w[0].hash, w[1].hash))
    }

    fn exts(&self) -> &[lodestar_classify::ext::Ext] {
        self.texts().exts.get_or_init(|| {
            let mut v = Vec::new();
            for f in self.item.files {
                if let Some(e) = lodestar_classify::ext::extension(f.name())
                    && !v.contains(&e)
                {
                    if !crate::memory::room_for_one(&mut v) {
                        break;
                    }
                    v.push(e);
                }
            }
            v
        })
    }

    /// Whether the query matches the torrent. `neutral` words never count
    /// (CSX-5 *Neutralize term*, §20.5.5).
    ///
    /// A torrent too large to judge (the core can't read it within its
    /// budget, CS-0a) matches nothing, and its text isn't read: the
    /// engine holds it as too large before any query reads it.
    pub fn matches(&self, node: &Node, neutral: &[String]) -> bool {
        !self.too_large() && self.matches_within(node, neutral)
    }

    /// [`Doc::matches`] without the size check, for the engine, which
    /// reads a query only once its torrent is within the core's budget.
    pub(crate) fn matches_within(&self, node: &Node, neutral: &[String]) -> bool {
        self.matches_compiled(&compiled(node), neutral)
    }

    /// [`Doc::matches`] for a compiled query.
    pub(crate) fn matches_compiled(&self, q: &Compiled, neutral: &[String]) -> bool {
        self.could_match(q) && self.eval(q, None, neutral)
    }

    /// Whether the cheap check leaves the full match to decide.
    pub(crate) fn could_match(&self, q: &Compiled) -> bool {
        self.check(q, false) != Tri::No
    }

    /// The full match, without the cheap check first.
    #[cfg(test)]
    pub(crate) fn eval_full(&self, node: &Node) -> bool {
        self.eval(&compile(node), None, &[])
    }

    /// The cheap check. Inside `file:(…)` (`in_file`), *yes* and *no*
    /// must hold for every file alike.
    fn check(&self, q: &Compiled, in_file: bool) -> Tri {
        // Titles aren't among the keys, except inside `file:(…)`, where
        // every text field reads that file's name or path.
        let keyed = |field: &TextField| in_file || *field != TextField::Title;
        match q {
            Compiled::All => Tri::Yes,
            Compiled::And(of) => {
                let mut all = Tri::Yes;
                for c in of {
                    match self.check(c, in_file) {
                        Tri::No => return Tri::No,
                        Tri::Maybe => all = Tri::Maybe,
                        Tri::Yes => {}
                    }
                }
                all
            }
            Compiled::Or(of) => {
                let mut any = Tri::No;
                for c in of {
                    match self.check(c, in_file) {
                        Tri::Yes => return Tri::Yes,
                        Tri::Maybe => any = Tri::Maybe,
                        Tri::No => {}
                    }
                }
                any
            }
            Compiled::Not(of) => match self.check(of, in_file) {
                Tri::Yes => Tri::No,
                Tri::No => Tri::Yes,
                Tri::Maybe => Tri::Maybe,
            },
            Compiled::Word {
                field,
                whole,
                parts,
                ..
            } if keyed(field) => {
                if self.could_have(whole, parts) {
                    Tri::Maybe
                } else {
                    Tri::No
                }
            }
            Compiled::Phrase { field, parts, .. } if keyed(field) => {
                if parts.is_empty()
                    || !parts.iter().all(|t| self.has_key(t))
                    || !self.could_follow(parts)
                {
                    Tri::No
                } else {
                    Tri::Maybe
                }
            }
            Compiled::Prefix {
                field,
                start: Some(k),
                ..
            } if keyed(field) && !self.keys().could_start(*k) => Tri::No,
            Compiled::Near { field, words, slop } if keyed(field) => {
                if words.iter().all(|w| self.could_have(&w.whole, &w.parts))
                    && !self.never_near(words, words.len() as u32 + slop)
                {
                    Tri::Maybe
                } else {
                    Tri::No
                }
            }
            Compiled::Range { field, lo, hi } => self.check_range(*field, *lo, *hi, in_file),
            Compiled::Ext { any } => {
                let has = self
                    .exts()
                    .iter()
                    .any(|e| any.iter().any(|a| a == e.as_str()));
                match (has, in_file) {
                    (false, _) => Tri::No,
                    (true, true) => Tri::Maybe,
                    (true, false) => Tri::Yes,
                }
            }
            Compiled::Tag { keys, .. } => {
                if keys.iter().any(|k| self.tag_keys().contains(k)) {
                    Tri::Maybe
                } else {
                    Tri::No
                }
            }
            Compiled::File(of) => match self.check(of, true) {
                Tri::No => Tri::No,
                _ => Tri::Maybe,
            },
            Compiled::Leaf(node) => Tri::of(self.leaf(node)),
            _ => Tri::Maybe,
        }
    }

    /// The cheap check of a numeric range.
    fn check_range(&self, field: NumField, lo: Option<u64>, hi: Option<u64>, in_file: bool) -> Tri {
        let inside = |v: u64| lo.is_none_or(|l| v >= l) && hi.is_none_or(|h| v <= h);
        if in_file && field == NumField::Size {
            // The sizes `file:(…)` reads lie between these, so a
            // range that misses them misses every file.
            let (min, max) = self.content().file_sizes;
            let reachable = lo.is_none_or(|l| l <= max) && hi.is_none_or(|h| h >= min);
            let any = reachable
                && self
                    .item
                    .files
                    .iter()
                    .take(crate::MATCH_FILES)
                    .any(|f| !f.padding && inside(f.size));
            if any { Tri::Maybe } else { Tri::No }
        } else {
            Tri::of(self.any_number(field, None, inside))
        }
    }

    /// Whether `f` holds for any text of `field`: inside `file:(…)`, that
    /// file's name or path. A judgment that was stopped has only the first
    /// files' texts ([`keep_texts`]): the rest hold nothing.
    fn any_text(&self, field: TextField, file: Option<usize>, f: &dyn Fn(&Text) -> bool) -> bool {
        match file {
            Some(i) => match field {
                TextField::Name => self.file_names().get(i).is_some_and(f),
                _ => self.files().get(i).is_some_and(f),
            },
            None => match field {
                TextField::Name => f(self.name()),
                TextField::Path => self.files().iter().any(f),
                TextField::Title => self.titles().iter().any(f),
                TextField::Any => f(self.name()) || self.files().iter().any(f),
            },
        }
    }

    fn eval(&self, q: &Compiled, file: Option<usize>, neutral: &[String]) -> bool {
        // Inside `file:(…)`, text and size clauses read that one file.
        let texts = |field: TextField, f: &dyn Fn(&Text) -> bool| self.any_text(field, file, f);
        match q {
            Compiled::All => true,
            Compiled::And(of) => of.iter().all(|n| self.eval(n, file, neutral)),
            Compiled::Or(of) => of.iter().any(|n| self.eval(n, file, neutral)),
            Compiled::Not(of) => !self.eval(of, file, neutral),
            Compiled::Word {
                field,
                whole,
                parts,
                folds,
            } => {
                if neutralized(folds, neutral) {
                    return false;
                }
                let (whole, parts) = live(whole, parts, neutral);
                match (field, file) {
                    (TextField::Any, None) => self.word_anywhere(&whole, parts),
                    _ => None,
                }
                .unwrap_or_else(|| texts(*field, &|t| has_word(t, &whole, parts)))
            }
            // Every word of a phrase or NEAR is needed: a neutralized one
            // makes the clause false, wherever it stands.
            Compiled::Phrase {
                field,
                parts,
                folds,
                words,
            } => {
                if neutralized(folds, neutral) {
                    false
                } else if neutral.is_empty() || !parts.iter().any(|p| p.dead(neutral)) {
                    texts(*field, &|t| sequence(t, parts))
                } else {
                    texts(*field, &|t| phrase_live(t, words, neutral))
                }
            }
            Compiled::Near { field, words, slop } => {
                if words.iter().any(|w| neutralized(&w.folds, neutral)) {
                    return false;
                }
                let words = live_near(words, neutral);
                texts(*field, &|t| has_near(t, &words, *slop))
            }
            // Prefixes and fuzzy words read each distinct token once. A
            // token that's a neutralized word doesn't count.
            Compiled::Prefix {
                field,
                prefix,
                start,
            } => {
                let starts = |t: &str| t.starts_with(&**prefix) && !neutral_token(t, neutral);
                !prefix.is_empty()
                    && match (field, file) {
                        (TextField::Any, None) => {
                            self.keys().vocabulary_starting(prefix, *start).any(starts)
                        }
                        _ => texts(*field, &|t| t.toks.iter().any(|x| starts(t.text(x)))),
                    }
            }
            Compiled::Fuzzy {
                field,
                word,
                distance,
            } => {
                let near = |t: &str| word.near(t, *distance) && !neutral_token(t, neutral);
                match (field, file) {
                    (TextField::Any, None) => self
                        .keys()
                        .vocabulary_near(word.chars.len(), word.has, usize::from(*distance))
                        .any(|t| {
                            within_edits(t, &word.chars, usize::from(*distance))
                                && !neutral_token(t, neutral)
                        }),
                    _ => texts(*field, &|t| t.toks.iter().any(|x| near(t.text(x)))),
                }
            }
            Compiled::Range { field, lo, hi } => {
                let inside = |v: u64| lo.is_none_or(|l| v >= l) && hi.is_none_or(|h| v <= h);
                self.any_number(*field, file, inside)
            }
            Compiled::Ext { any } => {
                let has = |f: &FileInfo| {
                    lodestar_classify::ext::extension(f.name())
                        .is_some_and(|e| any.iter().any(|a| a == e.as_str()))
                };
                match file {
                    Some(i) => has(&self.item.files[i]),
                    None => self.item.files.iter().any(has),
                }
            }
            Compiled::Tag { tags, .. } => tags.iter().any(|t| self.has_tag(t)),
            Compiled::File(of) => {
                file.is_none()
                    && (0..self.item.files.len().min(crate::MATCH_FILES))
                        .any(|i| !self.item.files[i].padding && self.eval(of, Some(i), neutral))
            }
            Compiled::Leaf(node) => self.leaf(node),
        }
    }

    /// A word anywhere in the name or paths, from the torrent's distinct
    /// token texts where they decide it: one of its whole forms is there,
    /// or its one part, or one of its parts isn't. Several parts all
    /// there need their positions, so `None` leaves it to the texts.
    fn word_anywhere(&self, whole: &[Term], parts: &[Term]) -> Option<bool> {
        let keys = self.keys();
        let has = |t: &Term| keys.has_exact(t.hash, &t.text);
        if whole.iter().any(has) {
            return Some(true);
        }
        match parts {
            [] => Some(false),
            [one] => Some(has(one)),
            _ if !parts.iter().all(has) => Some(false),
            _ => None,
        }
    }

    /// The clauses that read neither text nor files.
    fn leaf(&self, node: &Node) -> bool {
        match node {
            Node::Date { field, from, to } => {
                let Some(f) = self.facts else { return false };
                self.read_time.set(true);
                let at = match field {
                    DateField::Discovered => f.discovered_at,
                    // Swarm health comes after ingest: a rule sees a
                    // torrent as never seen, like search before a scrape.
                    DateField::Seen => return false,
                };
                let resolve = |w: &When| match *w {
                    When::Ago(secs) => f.now - secs,
                    When::At(t) => t,
                };
                from.as_ref().is_none_or(|w| at >= resolve(w))
                    && to.as_ref().is_none_or(|w| at <= resolve(w))
            }
            Node::Flag { name, value } => self.flag(name) == *value,
            Node::Hash { hash } => self.item.hashes.iter().any(|h| hex(h) == *hash),
            // Provenance is the search index's (SRC-3, §18.6): the judge
            // doesn't see it, so, like `seen:`, it matches nothing here.
            Node::Verified { .. } | Node::Source { .. } | Node::Network { .. } => false,
            // A payload signature is the search index's (GS-0); rules block
            // payloads through CS-8's keys instead.
            Node::Sig { .. } => false,
            // Rules never hold it: only the server's own search does.
            Node::IdAtMost { .. } => false,
            // Regex search is the search index's (RX-1): the judge doesn't run it.
            Node::Regex { .. } => false,
            // Rules have no time zone: UTC.
            Node::TimeOfDay { from, to } => self.facts.is_some_and(|f| {
                self.read_time.set(true);
                lodestar_search::in_time(
                    lodestar_search::minute_of_day(f.discovered_at, 0),
                    *from,
                    *to,
                )
            }),
            Node::Share { by, cat, lo, hi } => {
                let Some(f) = self.facts else { return false };
                let Some(c) = Category::ALL.iter().find(|c| c.as_str() == cat) else {
                    return false;
                };
                let pct = match by {
                    ShareBy::Count => f.class.composition.pct_count(*c),
                    ShareBy::Bytes => f.class.composition.pct_bytes(*c),
                };
                (*lo..=*hi).contains(&pct)
            }
            _ => unreachable!("compile keeps only these as leaves"),
        }
    }

    /// Whether any value of a numeric field satisfies `f`. Enrichment is
    /// only built for the fields that need it.
    fn any_number(&self, field: NumField, file: Option<usize>, f: impl Fn(u64) -> bool) -> bool {
        if let (Some(i), NumField::Size) = (file, field) {
            return f(self.item.files[i].size);
        }
        let content = self.content();
        let list = |pick: fn(&DocEnrichment) -> &[u64]| {
            self.enrichment()
                .is_some_and(|e| pick(e).iter().any(|v| f(*v)))
        };
        match field {
            NumField::Size => f(self.total_size()),
            NumField::Files => f(content.count),
            NumField::Largest => content.largest.is_some_and(&f),
            NumField::Piece => self.facts.is_some_and(|x| f(x.piece_len)),
            NumField::Year => list(|e| &e.years),
            NumField::Season => list(|e| &e.seasons),
            NumField::Episode => list(|e| &e.episodes),
            NumField::Junk => self.enrichment().is_some_and(|e| f(e.junk)),
            // Never scraped at ingest: unknown matches no range (§10.12).
            NumField::Seeders | NumField::Leechers | NumField::Trackers | NumField::Dht => false,
        }
    }

    /// The torrent's size, as `size:` reads it: its files' together, less
    /// what counts as padding. Without its whole file list, the stated
    /// one ([`Doc::releases`]).
    fn total_size(&self) -> u64 {
        match self.facts {
            Some(f) if !self.whole_list() => f.size,
            _ => self.content().bytes,
        }
    }

    /// Whether the torrent's file list is complete: not a partial import
    /// ([`lodestar_store::flags::FILES_PARTIAL`]) nor an import candidate,
    /// or a held name, which have no list. One judged with files and
    /// without facts is a fetched info dict, whose list is always whole.
    pub(crate) fn whole_list(&self) -> bool {
        !self.item.files.is_empty()
            && self
                .facts
                .is_none_or(|f| f.flags & lodestar_store::flags::FILES_PARTIAL == 0)
    }

    /// Whether the rest of this torrent's files could change what `node`
    /// answers, either way: it reads the files at all, and not all of them
    /// are listed.
    pub(crate) fn undecided(&self, node: &Node) -> bool {
        !self.whole_list() && turns_on_files(node)
    }

    /// [`Doc::matches_within`] for a query that lets a torrent through (an
    /// exception's, an override's or its scope): one that waits for the
    /// whole file list ([`waits_for_files`]) doesn't match without it.
    pub(crate) fn releases(&self, node: &Node) -> bool {
        (self.whole_list() || !waits_for_files(node)) && self.matches_within(node, &[])
    }

    fn content(&self) -> &Content {
        self.texts().content.get_or_init(|| {
            let mut c = Content {
                file_sizes: (u64::MAX, 0),
                ..Content::default()
            };
            for file in self.item.files.iter().filter(|f| !f.padding) {
                c.count += 1;
                c.bytes = c.bytes.saturating_add(file.size);
                c.largest = Some(c.largest.map_or(file.size, |l: u64| l.max(file.size)));
            }
            for f in self
                .item
                .files
                .iter()
                .take(crate::MATCH_FILES)
                .filter(|f| !f.padding)
            {
                c.file_sizes = (c.file_sizes.0.min(f.size), c.file_sizes.1.max(f.size));
            }
            c
        })
    }

    fn flag(&self, name: &str) -> bool {
        if name == "ambiguous" {
            return self.enrichment().is_some_and(|e| e.ambiguous);
        }
        self.facts
            .is_some_and(|f| flag_names(f.flags).any(|n| n == name))
    }
}

/// The tags of a torrent read as Adult, and their keys, from its
/// enrichment as found (`e`, with keys `keys`): [`RuleEnrichment::new`]
/// reads the classification only for its first tags, the content type and
/// then the adult kind, and [`Classification::as_adult`] changes nothing
/// else it reads (`adult` is `found.as_adult()`). `None` where the tags
/// aren't laid out so, or two of them share a key, when the Adult reading
/// builds its enrichment again. Debug builds check them against that.
fn adult_tags<'a>(
    e: &'a DocEnrichment,
    found: &Classification,
    adult: &Classification,
    keys: &IdSet,
) -> Option<(AdultTags<'a>, IdSet)> {
    use lodestar_search::query::TagKey;
    let tag = |key: TagKey, value: &str| format!("{}:{}", key.as_str(), value.to_lowercase());
    let kind = |c: &Classification| c.adult_kind.map(|k| tag(TagKey::Adult, k.as_str()));
    let adult_kind = kind(adult)?;
    if *e.tags.first()? != tag(TagKey::Type, found.content_type.as_str())
        || adult.content_type != lodestar_classify::ContentType::Adult
        || keys.len() != e.tags.len()
    {
        return None;
    }
    let (kind, rest) = match kind(found) {
        // The kind was there already, and stays.
        Some(k) if e.tags.get(1) == Some(&k) && k == adult_kind => (None, &e.tags[1..]),
        Some(_) => return None,
        None if e.tags.contains(&adult_kind) => return None,
        None => (Some(adult_kind), &e.tags[1..]),
    };
    let tags = AdultTags {
        found: e,
        first: tag(TagKey::Type, adult.content_type.as_str()),
        kind,
        rest,
    };
    let mut adult_keys = keys.clone();
    adult_keys.remove(&prefilter::tag_key(&e.tags[0]));
    adult_keys.extend(
        std::iter::once(&tags.first)
            .chain(tags.kind.as_ref())
            .map(|t| prefilter::tag_key(t)),
    );
    #[cfg(debug_assertions)]
    {
        let fresh = RuleEnrichment::new(&Record::new(adult), Some(&adult.composition));
        let derived: Vec<&String> = tags.iter().collect();
        assert_eq!(
            derived,
            fresh.tags.iter().collect::<Vec<_>>(),
            "the Adult reading's tags"
        );
        assert_eq!(
            DocEnrichment {
                tags: Vec::new(),
                ..(*fresh).clone()
            },
            DocEnrichment {
                tags: Vec::new(),
                ..e.clone()
            },
            "the Adult reading's enrichment"
        );
        assert_eq!(
            adult_keys,
            prefilter::tag_keys(Some(&fresh)),
            "the Adult reading's tag keys"
        );
    }
    Some((tags, adult_keys))
}

fn hex(h: &[u8; 20]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

/// A word: its whole or compound form as one token, or its parts in a row.
fn has_word(field: &Text, whole: &[Term], parts: &[Term]) -> bool {
    whole
        .iter()
        .any(|w| field.toks.iter().any(|t| field.is(t, w.hash, &w.text)))
        || sequence(field, parts)
}

/// The terms at consecutive positions. Each place of the first term
/// looks the rest up by position, so the cost grows with the text, not
/// its square.
fn sequence(field: &Text, words: &[Term]) -> bool {
    let Some((first, rest)) = words.split_first() else {
        return false;
    };
    crate::work::tick(field.toks.len());
    field
        .toks
        .iter()
        .filter(|t| field.is(t, first.hash, &first.text))
        .any(|start| {
            rest.iter().zip(1..).all(|(w, i)| {
                field
                    .at(start.position + i)
                    .any(|t| field.is(t, w.hash, &w.text))
            })
        })
}

/// Every word within a window of `slop` extra positions, in any order:
/// for some place of the first word, every word has a place within the
/// window. A word of several parts takes up their span, and distances
/// run between the nearest ends of two spans (§16), so `1080p NEAR/1 x`
/// allows one token between `p` and `x`, as a single word would.
///
/// Names are untrusted and can repeat a word thousands of times. Each
/// word's places are listed once, in order, and each place of the first
/// word finds the nearest of every other word's by binary search, so the
/// cost grows with the text times its logarithm, whatever the slop.
fn has_near(field: &Text, words: &[Operand], slop: u32) -> bool {
    let Some((first, rest)) = words.split_first() else {
        return false;
    };
    let span = words.len() as u32 + slop;
    // Words of one token each, the usual case: each place of the first
    // word against every token, as cheap as it gets for an ordinary name.
    // Past a few places, the listed search below takes over.
    if words
        .iter()
        .all(|w| w.whole.is_empty() && w.parts.len() == 1)
    {
        fn places<'a>(field: &'a Text, w: &'a Operand) -> impl Iterator<Item = u32> + 'a {
            let w = &w.parts[0];
            crate::work::tick(field.toks.len());
            field
                .toks
                .iter()
                .filter(move |t| field.is(t, w.hash, &w.text))
                .map(|t| t.position)
        }
        let mut found = 0;
        for p0 in places(field, first) {
            found += 1;
            if found > SCANS {
                break;
            }
            if rest
                .iter()
                .all(|w| places(field, w).any(|p| p.abs_diff(p0) < span))
            {
                return true;
            }
        }
        if found <= SCANS {
            return false;
        }
    }
    let first = Places::of(field, first);
    let rest: Vec<Places> = rest.iter().map(|w| Places::of(field, w)).collect();
    first.all().any(|a| rest.iter().all(|w| w.within(a, span)))
}

/// Plain scans of a text's tokens for the first word's places before
/// NEAR lists every word's: as cheap for an ordinary name, and bounded
/// by the text's length times this.
const SCANS: u32 = 8;

/// A NEAR word's places in one text, each list by first position: its
/// parts in a row (`width` positions after the first), and its whole
/// forms (one position each).
struct Places {
    parts: Vec<u32>,
    width: u32,
    whole: Vec<u32>,
}

impl Places {
    fn of(field: &Text, w: &Operand) -> Places {
        crate::work::tick(field.toks.len());
        let mut p = Places {
            parts: Vec::new(),
            width: w.parts.len().saturating_sub(1) as u32,
            whole: Vec::new(),
        };
        for t in &field.toks {
            if let Some((head, tail)) = w.parts.split_first()
                && field.is(t, head.hash, &head.text)
                && tail.iter().zip(1..).all(|(x, i)| {
                    field
                        .at(t.position + i)
                        .any(|t| field.is(t, x.hash, &x.text))
                })
            {
                p.parts.push(t.position);
                continue;
            }
            if w.whole.iter().any(|x| field.is(t, x.hash, &x.text)) {
                p.whole.push(t.position);
            }
        }
        p.parts.sort_unstable();
        p.whole.sort_unstable();
        p
    }

    /// Every place, as first and last positions.
    fn all(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        let parts = self.parts.iter().map(|&p| (p, p + self.width));
        parts.chain(self.whole.iter().map(|&p| (p, p)))
    }

    /// Whether a place is fewer than `span` positions from `(a0, a1)`,
    /// between nearest ends. For a place `(b, b + w)` that is
    /// `a0 - (span - 1) - w <= b <= a1 + span - 1`; the first place at or
    /// after the low end, found by binary search, answers it.
    fn within(&self, (a0, a1): (u32, u32), span: u32) -> bool {
        let near = |list: &[u32], w: u32| {
            crate::work::tick(list.len().max(1).ilog2() as usize + 1);
            let lo = i64::from(a0) - i64::from(span) + 1 - i64::from(w);
            let hi = i64::from(a1) + i64::from(span) - 1;
            let i = list.partition_point(|&b| i64::from(b) < lo);
            list.get(i).is_some_and(|&b| i64::from(b) <= hi)
        };
        near(&self.parts, self.width) || near(&self.whole, 0)
    }
}

/// [`edit_distance`], for the prefilter's tests.
#[cfg(test)]
pub(crate) fn edit_distance_of(a: &str, b: &[char]) -> usize {
    edit_distance(a, b)
}

#[cfg(test)]
fn edit_distance(a: &str, b: &[char]) -> usize {
    // Token texts are at most 64 bytes, so a row fits on the stack.
    let mut stack = [0usize; 66];
    let mut heap = Vec::new();
    let row: &mut [usize] = if b.len() < stack.len() {
        &mut stack[..=b.len()]
    } else {
        heap.resize(b.len() + 1, 0);
        &mut heap
    };
    for (j, r) in row.iter_mut().enumerate() {
        *r = j;
    }
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = if ca == *cb {
                prev
            } else {
                1 + prev.min(row[j]).min(cur)
            };
            prev = cur;
        }
    }
    row[b.len()]
}

/// Whether `a` is within `d` edits of `b`: [`edit_distance`], stopping
/// at the first row whose every cell is over `d`. A row's least cell is
/// never below the previous row's, so no later row could come back
/// within the distance. Most texts a fuzzy word is held to differ in
/// their first few characters, so this reads a few rows, not all.
fn within_edits(a: &str, b: &[char], d: usize) -> bool {
    let mut stack = [0usize; 66];
    let mut heap = Vec::new();
    let row: &mut [usize] = if b.len() < stack.len() {
        &mut stack[..=b.len()]
    } else {
        heap.resize(b.len() + 1, 0);
        &mut heap
    };
    for (j, r) in row.iter_mut().enumerate() {
        *r = j;
    }
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        let mut least = row[0];
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = if ca == *cb {
                prev
            } else {
                1 + prev.min(row[j]).min(cur)
            };
            least = least.min(row[j + 1]);
            prev = cur;
        }
        if least > d {
            return false;
        }
    }
    row[b.len()] <= d
}

#[cfg(test)]
#[path = "matcher_reference.rs"]
mod reference;

#[cfg(test)]
#[path = "matcher_old.rs"]
mod old;

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_classify::{ContentType, classify};
    use lodestar_search::parse;
    use proptest::prelude::*;

    fn files(paths: &[(&str, u64)]) -> Vec<FileInfo> {
        paths
            .iter()
            .map(|(p, s)| FileInfo::new(p.split('/').map(str::to_owned).collect(), *s))
            .collect()
    }

    fn check(name: &str, paths: &[(&str, u64)], query: &str) -> bool {
        let f = files(paths);
        let class = classify(name, &f);
        let facts = Facts {
            class: &class,
            size: f.iter().map(|f| f.size).sum(),
            piece_len: 1 << 20,
            flags: lodestar_store::flags::PRIVATE,
            discovered_at: 1_000_000,
            now: 1_000_000 + 3600,
        };
        let item = Item {
            hashes: &[[0xab; 20]],
            name,
            files: &f,
            content_type: class.content_type,
        };
        let doc = Doc::new(&item, Some(&facts));
        let q = parse(query).unwrap();
        let ours = doc.matches(&q, &[]);
        assert_eq!(
            ours,
            reference::matches(&item, Some(&facts), &q, &[]),
            "{query}"
        );
        ours
    }

    proptest! {
        /// What the core's read holds follows what it read: past the
        /// first reservation, each buffer is at most twice what it keeps,
        /// however many files the torrent lists.
        #[test]
        fn read_holds_what_it_reads(
            n in 0usize..3_000,
            path in "[a-z0-9]{0,3}",
            name in "[a-z]{1,8}",
        ) {
            let f: Vec<FileInfo> = (0..n)
                .map(|i| FileInfo::new(vec![format!("{path}{}", i % 7)], 1))
                .collect();
            let item = Item { hashes: &[[1; 20]], name: &name, files: &f, content_type: ContentType::Other };
            let doc = Doc::new(&item, None);
            let (texts, apart, _) = doc.read_whole();
            let tokens: Vec<_> = texts.iter().flatten().collect();
            let first = 32 + RESERVE_FILES * 24 + crate::normalize::most_tokens(64);
            // The first block, and each after it at most twice the one
            // before, with room left for one text.
            let most = first + 3 * tokens.len() + crate::normalize::most_tokens(16);
            let texts_most = (RESERVE_FILES + 1).max(2 * texts.len());
            prop_assert!(
                texts.bytes() <= most * size_of::<crate::normalize::Token>()
                    + texts_most * size_of::<(u32, u32)>()
            );
            prop_assert!(apart.capacity() <= RESERVE_FILES.max(2 * apart.len()));
            // Nothing is reserved that the text doesn't account for.
            let bytes: usize = name.len() + f.iter().map(|f| f.path.iter().map(String::len).sum::<usize>() + 1).sum::<usize>();
            let extra = tokens.iter().filter(|t| t.extra()).count();
            prop_assert!(tokens.len() - extra <= 2 * bytes + 1);
            // Each text here is one word.
            prop_assert!(extra <= crate::normalize::MAX_FORMS * (n + 1));
        }
    }

    /// A classification with any of what the enrichment is made of: a
    /// release's, with some fields as no name gives them.
    fn any_class() -> impl Strategy<Value = Classification> {
        use lodestar_release_parser::{AudioCodec, Hdr};
        let name = prop::sample::select(vec![
            MOVIE,
            "Show.S01E02-E04.German.DL.2160p.HDR.HEVC.TrueHD.Atmos-GRP",
            "Some Artist - An Album (2004) [FLAC]",
            "plain words",
            "xxx.Title.2011.1080p",
            "",
        ]);
        let text = || {
            prop::sample::select(vec![
                "",
                "GRP",
                "Grp",
                "GR\u{DC}PPE",
                "\u{39F}\u{394}\u{39F}\u{3A3}",
                "a, B",
                "\u{130}x",
            ])
        };
        let ways = (
            prop::collection::vec(prop::sample::select(Hdr::ALL), 0..4),
            prop::collection::vec(prop::sample::select(AudioCodec::ALL), 0..4),
            prop::collection::vec(prop::sample::select(vec!["de", "en", "fr"]), 0..4),
            prop::option::of(text()),
            prop::collection::vec(text(), 0..4),
            prop::option::of(text()),
            any::<bool>(),
        );
        (name, ways).prop_map(
            |(name, (hdr, audio, languages, group, alts, title, adult))| {
                let mut c = classify(name, &files(FILES));
                let r = &mut c.title.release;
                (r.hdr, r.audio, r.languages) = (hdr, audio, languages);
                r.group = group.map(str::to_owned);
                r.alt_titles = alts.into_iter().map(str::to_owned).collect();
                r.title = title.map_or(std::mem::take(&mut r.title), str::to_owned);
                if adult { c.as_adult() } else { c }
            },
        )
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(3000))]

        /// The tags' keys and the titles read from a classification are
        /// those of the enrichment made from its record.
        #[test]
        fn a_classification_reads_as_its_enrichment(class in any_class()) {
            let e = RuleEnrichment::new(&Record::new(&class), Some(&class.composition));
            prop_assert_eq!(prefilter::class_tag_keys(&class), prefilter::tag_keys(Some(&e)));
            prop_assert_eq!(lodestar_search::class_titles(&class).collect::<Vec<_>>(), &e.titles[..]);
        }

        /// Every rule matches as the reference has it, which makes the whole
        /// enrichment for each, whatever the classification holds, as found
        /// and as Adult. One judgment answers them all, so a field is read
        /// before and after the enrichment is made.
        #[test]
        fn any_classification_agrees_with_the_reference(
            class in any_class(),
            queries in prop::collection::vec(prop::sample::select(vec![
                "matrix", "title:matrix", "title:grp", "year:1999", "year:>2000", "season:1",
                "episode:3", "junk:>0", "res:1080p", "group:grp", "lang:de", "hdr:hdr10",
                "audio:flac", "type:movie", "type:adult", "has:sample", "video:>50%",
                "-res:1080p", "title:matrix -group:grp", "size:>1kb", "codec:x264", "codec:x265",
                "group:gr\u{FC}ppe",
            ]), 1..8),
        ) {
            let f = files(FILES);
            let facts = |class| Facts {
                class,
                size: 1 << 30,
                piece_len: 1 << 20,
                flags: 0,
                discovered_at: 1_000_000,
                now: 1_000_000 + 3600,
            };
            let item = |c: &Classification| Item {
                hashes: &[[0xab; 20]],
                name: MOVIE,
                files: &f,
                content_type: c.content_type,
            };
            let adult = class.as_adult();
            let (found, as_adult) = (item(&class), item(&adult));
            let (found_facts, adult_facts) = (facts(&class), facts(&adult));
            let doc = Doc::new(&found, Some(&found_facts));
            let second = doc.as_adult(&as_adult, Some(&adult_facts));
            for q in &queries {
                let node = parse(q).expect("parses");
                for (d, item, facts) in
                    [(&doc, &found, &found_facts), (&second, &as_adult, &adult_facts)]
                {
                    let expected = reference::matches(item, Some(facts), &node, &[]);
                    prop_assert_eq!(d.matches(&node, &[]), expected, "{} as {:?}", q, item.content_type);
                }
            }
        }
    }

    const MOVIE: &str = "The.Matrix.1999.1080p.BluRay.x264-GRP";
    const FILES: &[(&str, u64)] = &[
        ("The.Matrix.1999.1080p.BluRay.x264-GRP.mkv", 8 << 30),
        ("Sample/sample.mkv", 50 << 20),
        ("readme.txt", 100),
    ];

    #[test]
    fn text() {
        assert!(check(MOVIE, FILES, "matrix"));
        assert!(check(MOVIE, FILES, "\"the matrix\""));
        assert!(!check(MOVIE, FILES, "\"matrix the\""));
        assert!(check(MOVIE, FILES, "x264"));
        assert!(check(MOVIE, FILES, "mat*"));
        assert!(check(MOVIE, FILES, "~matirx"));
        assert!(check(MOVIE, FILES, "path:readme"));
        assert!(!check(MOVIE, FILES, "name:readme"));
        assert!(check(MOVIE, FILES, "title:matrix"));
        assert!(check(MOVIE, FILES, "matrix NEAR/3 bluray"));
        assert!(!check(MOVIE, FILES, "matrix NEAR/1 bluray"));
        assert!(check(MOVIE, FILES, "matrix -cam"));
        assert!(!check(MOVIE, FILES, "matrix cam"));
        assert!(check(MOVIE, FILES, "cam | matrix"));
        // A phrase across a folder and its file.
        assert!(check(MOVIE, FILES, "\"sample sample\""));
        assert!(!check(MOVIE, FILES, "\"mkv sample\""));
    }

    #[test]
    fn near_words_of_several_tokens() {
        // `1080p`, `BluRay` and `x264` split into parts: the at 0, matrix
        // 1, 1999 2, 1080 p 3–4, blu ray 5–6, x 264 7–8, grp 9. Each
        // matches as its parts in a row, and distances run from the
        // nearest end.
        assert!(check(MOVIE, FILES, "1080p NEAR/1 bluray"));
        assert!(check(MOVIE, FILES, "bluray NEAR/1 1080p"));
        assert!(check(MOVIE, FILES, "1080p NEAR/2 x264"));
        assert!(!check(MOVIE, FILES, "1080p NEAR/1 x264"));
        assert!(check(MOVIE, FILES, "x264 NEAR/1 grp"));
        assert!(check(MOVIE, FILES, "1999 NEAR/2 1080p NEAR/2 bluray"));
        assert!(!check(MOVIE, FILES, "1999 NEAR/2 1080p NEAR/2 x264"));
        assert!(!check(MOVIE, FILES, "1080p NEAR/3 grp"));
        assert!(check(MOVIE, FILES, "1080p NEAR/4 grp"));
        assert!(check(MOVIE, FILES, "matrix NEAR/1 1080p"));
        assert!(!check(MOVIE, FILES, "matrix NEAR/2 x264"));
        assert!(check(MOVIE, FILES, "-(1080p NEAR/1 grp)"));
        assert!(!check(MOVIE, FILES, "-(1080p NEAR/2 x264)"));
        // The same word twice may be the same place, as before.
        assert!(check(MOVIE, FILES, "1080p NEAR/1 1080p"));
        // A part of a compound token is a word of its own.
        assert!(check(MOVIE, FILES, "264 NEAR/1 grp"));
        // Both sides of a compound: `web-dl` matches `WEBDL`, and the parts.
        let tv = [("Show.S01E02.WEBDL.x265.mkv", 1 << 30)];
        assert!(check("Show.S01E02.WEBDL.x265", &tv, "web-dl NEAR/1 x265"));
        assert!(check("Show.S01E02.WEB-DL.x265", &tv, "webdl NEAR/1 s01e02"));
        assert!(check(
            "Show.S01E02.WEB-DL.x265",
            &tv,
            "web-dl NEAR/1 s01e02"
        ));
        assert!(check("Show.S01E02.DD+5.1.x265", &tv, "dd+ NEAR/1 5.1"));
        // A form of only some of the parts doesn't stand for the word.
        assert!(!check(
            "Show WEBDL",
            &tv,
            "name:web-dl.x265 NEAR/1 name:show"
        ));
        // Parts out of order aren't the word.
        assert!(!check("p 1080 Show", &tv, "name:1080p NEAR/5 name:show"));
    }

    #[test]
    fn fields() {
        assert!(check(MOVIE, FILES, "type:movie res:1080p year:1999"));
        assert!(!check(MOVIE, FILES, "type:tv"));
        assert!(check(MOVIE, FILES, "size:>4GB files:3 ext:mkv"));
        assert!(!check(MOVIE, FILES, "ext:exe"));
        assert!(check(MOVIE, FILES, "has:sample private:yes"));
        assert!(check(MOVIE, FILES, "bytes:video>90%"));
        assert!(check(MOVIE, FILES, "discovered:<1d"));
        assert!(!check(MOVIE, FILES, "discovered:<30m"));
        assert!(check(MOVIE, FILES, &format!("hash:{}", "ab".repeat(20))));
        assert!(check(MOVIE, FILES, "file:(ext:mkv size:>1GB)"));
        assert!(!check(MOVIE, FILES, "file:(ext:txt size:>1GB)"));
        assert!(check(MOVIE, FILES, "file:(sample ext:mkv)"));
        assert!(!check(MOVIE, FILES, "file:(readme ext:mkv)"));
        assert!(check(MOVIE, FILES, "file:(-sample ext:mkv)"));
        assert!(check(MOVIE, FILES, "file:(name:sample -name:matrix)"));
        assert!(check(MOVIE, FILES, "junk:<20"));
    }

    #[test]
    fn neutralized_words_never_count() {
        let f = files(&[("a.mkv", 1)]);
        let item = Item {
            hashes: &[[0; 20]],
            name: "Alpha Beta",
            files: &f,
            content_type: ContentType::Video,
        };
        let doc = Doc::new(&item, None);
        let q = parse("alpha").unwrap();
        assert!(doc.matches(&q, &[]));
        assert!(!doc.matches(&q, &["alpha".to_owned()]));
        assert!(doc.matches(&parse("beta").unwrap(), &["alpha".to_owned()]));
        // Neutralizing makes a word false, so its negation true.
        assert!(doc.matches(&parse("-alpha").unwrap(), &["alpha".to_owned()]));
    }

    #[test]
    fn neutral_folds_are_runs_of_parts() {
        let has = |text: &str, w: &str| neutral_folds(text).iter().any(|f| **f == *neutral_key(w));
        assert!(has("amber.beacon", "amber.beacon"));
        assert!(has("amber.beacon", "amberbeacon"));
        assert!(has("web-dl.x264", "web-dl"));
        assert!(has("web.dl", "webdl"));
        assert!(has("x265 beacon", "x265"));
        assert!(has("ShowName", "ShowName"));
        // A phrase isn't one word, and single parts are tokens
        // ([`Term::dead`]), not runs.
        assert!(!has("amber beacon", "amberbeacon"));
        assert!(!has("amber beacon", "amber"));
        assert!(!has("x265 beacon", "x"));
        // Every spelling of a word has one key.
        for w in ["web-dl", "web.dl", "webdl", "WEB-DL"] {
            assert_eq!(neutral_key(w), "webdl", "{w}");
        }
    }

    #[test]
    fn a_neutralized_token_never_matches() {
        let f = files(&[("a.mkv", 1)]);
        let item = Item {
            hashes: &[[0; 20]],
            name: "Cedar Amber Beacon WEB-DL x265",
            files: &f,
            content_type: ContentType::Video,
        };
        let doc = Doc::new(&item, None);
        let n = |w: &str| vec![neutral_key(w)];
        for (q, neutral, matches) in [
            // Its parts in a row are the torrent's own words.
            ("AmberBeacon", "amber", false),
            ("\"cedar AmberBeacon\"", "amber", false),
            ("AmberBeacon NEAR/1 cedar", "amber", false),
            ("AmberBeacon", "beacon", false),
            ("AmberBeacon", "cedar", true),
            // A compound or whole form is a token of its own.
            ("web-dl", "web", true),
            ("x265", "x", true),
            ("\"web dl\"", "web", false),
            ("x265", "x265", false),
            // Another spelling of a neutralized word is the word.
            ("webdl", "web-dl", false),
            ("web.dl", "web-dl", false),
            ("webd*", "web-dl", false),
            ("amber.beacon", "amberbeacon", false),
            ("AmberBeacon", "amberbeacon", false),
            // A phrase is never one word.
            ("\"amber beacon\"", "amberbeacon", true),
            // A phrase word with a neutralized part matches its own
            // whole token, never the part on its own.
            ("\"web-dl x265\"", "x", true),
            ("\"web-dl x265\"", "web", true),
            ("\"amber beacon web-dl\"", "amber", false),
        ] {
            let q = parse(q).unwrap();
            assert_eq!(doc.matches(&q, &n(neutral)), matches, "{q:?} {neutral}");
        }
    }

    #[test]
    fn a_remembered_query_follows_its_address() {
        let f = files(&[("a.mkv", 1)]);
        let item = Item {
            hashes: &[[0; 20]],
            name: "Alpha Beta",
            files: &f,
            content_type: ContentType::Video,
        };
        let doc = Doc::new(&item, None);
        // The same place in memory, holding another query.
        let mut q = parse("alpha").unwrap();
        assert!(doc.matches(&q, &[]));
        q = parse("gamma").unwrap();
        assert!(!doc.matches(&q, &[]));
        q = parse("beta").unwrap();
        assert!(doc.matches(&q, &[]));
    }

    fn near_of(q: &str) -> (Vec<Operand>, u32) {
        match compile(&parse(q).unwrap()) {
            Compiled::Near { words, slop, .. } => (words, slop),
            c => panic!("{q:?} compiled to {c:?}"),
        }
    }

    fn phrase_of(q: &str) -> Vec<Term> {
        match compile(&parse(q).unwrap()) {
            Compiled::Phrase { parts, .. } => parts,
            c => panic!("{q:?} compiled to {c:?}"),
        }
    }

    /// Hostile names (§6) repeat a word thousands of times. Phrases and
    /// NEAR cost in proportion to the text (times its logarithm), held
    /// to a count of steps rather than a time: four times the text takes
    /// well under the sixteen times a square would.
    #[test]
    fn hostile_names_cost_in_proportion() {
        let far = format!("{}b", "x ".repeat(60));
        let cases: &[(&str, &str, &str)] = &[
            // Every place of the first word starts a phrase that fails late.
            ("a ", "b", "\"a a a a b c\""),
            ("1080p ", "x264", "\"1080p 1080p 1080p x265\""),
            // More places than the plain scans take, single tokens.
            ("a ", "b", "a NEAR/2 c"),
            ("a b ", "c", "a NEAR/50 d"),
            // The other word there, near only the last place, or near none.
            ("a ", "b", "a NEAR/1 b"),
            ("a ", &far, "a NEAR/50 b"),
            // Words of several tokens, near and far, and a wide slop.
            ("1080p.x264 ", "WEB-DL", "1080p NEAR/3 web-dl"),
            ("1080p.x264 ", "WEB-DL", "1080p NEAR/50 web-dl NEAR/50 dd+"),
            ("web dl x ", "z", "web-dl NEAR/5 web-dl NEAR/5 z"),
        ];
        for &(unit, tail, q) in cases {
            let text = |n: usize| fasttok::tokens(&format!("{}{tail}", unit.repeat(n)));
            let run = |t: &Text| -> (bool, u64) {
                crate::work::counted(|| {
                    if q.contains("NEAR") {
                        let (words, slop) = near_of(q);
                        has_near(t, &words, slop)
                    } else {
                        sequence(t, &phrase_of(q))
                    }
                })
            };
            let (small, big) = (text(1_000), text(4_000));
            let ((m1, w1), (m2, w2)) = (run(&small), run(&big));
            assert_eq!(m1, m2, "{q:?}");
            let n = big.toks.len() as u64;
            assert!(
                w2 <= 6 * w1,
                "{q:?}: {w1} steps, then {w2} on four times the text"
            );
            assert!(
                w2 <= 40 * n * u64::from(n.ilog2()),
                "{q:?}: {w2} steps on {n} tokens"
            );
            // As the search before it answered.
            let old = if q.contains("NEAR") {
                let (words, slop) = near_of(q);
                old::has_near(&small, &words, slop)
            } else {
                old::sequence(&small, &phrase_of(q))
            };
            assert_eq!(m1, old, "{q:?}");
        }
    }

    /// Names and paths of the words NEAR tests repeat, files sharing
    /// folders.
    fn near_text() -> impl Strategy<Value = String> {
        (
            prop::collection::vec(near_word(), 0..14),
            prop::collection::vec(prop::sample::select(vec![" ", ".", "-", "_", "+ "]), 14),
        )
            .prop_map(|(w, s)| {
                w.iter()
                    .zip(s)
                    .map(|(w, s)| format!("{w}{s}"))
                    .collect::<String>()
            })
    }

    fn near_torrent() -> impl Strategy<Value = (String, Vec<FileInfo>)> {
        let segs = prop::collection::vec(near_text(), 1..5);
        (
            near_text(),
            segs,
            prop::collection::vec((0usize..5, 0usize..5, 0usize..3), 0..6),
        )
            .prop_map(|(name, segs, layout)| {
                let files = layout
                    .iter()
                    .map(|&(a, b, depth)| {
                        let mut path: Vec<String> = (0..depth)
                            .map(|d| segs[(a + d) % segs.len()].clone())
                            .collect();
                        path.push(segs[b % segs.len()].clone());
                        FileInfo::new(path, 1)
                    })
                    .collect();
                (name, files)
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(3000))]
        /// The nearness the scan records turns a NEAR away only when the
        /// full match says no, inside `file:(…)` too, whatever the words,
        /// slop and folders.
        #[test]
        fn nearness_never_turns_a_match_away(
            (name, files) in near_torrent(),
            q in prop::collection::vec(near_word(), 2..4),
            slop in 1u32..9,
            other in prop::collection::vec(near_word(), 2..3),
            in_file in any::<bool>(),
        ) {
            let near = q.join(&format!(" NEAR/{slop} "));
            let query = if in_file { format!("file:({near})") } else { near.clone() };
            let compiled = compile(&parse(&query).unwrap());
            // The rule set's terms: this NEAR's, and another's.
            let another = compile(&parse(&other.join(" NEAR/2 ")).unwrap());
            let terms = prefilter::NearTerms::of([&compiled, &another].into_iter()).map(std::sync::Arc::new);
            let item = Item { hashes: &[[1; 20]], name: &name, files: &files, content_type: ContentType::Video };
            let full = Doc::new(&item, None).eval(&compiled, None, &[]);
            let doc = Doc::new(&item, None).with_near(terms.as_ref());
            if doc.check(&compiled, false) == Tri::No {
                prop_assert!(!full, "{} on {:?} {:?}", query, name, files);
            }
            prop_assert_eq!(doc.eval(&compiled, None, &[]), full);
        }
    }

    /// A negated word gates a rule away only where the torrent has it and
    /// it counts: a neutralized word never does (CSX-5 *Neutralize term*).
    #[test]
    fn lacks_gates_follow_neutralized_words() {
        let item = Item {
            hashes: &[[1; 20]],
            name: "Show.S01.WEB.x264-GRP",
            files: &[],
            content_type: ContentType::Video,
        };
        let doc = Doc::new(&item, None);
        for (q, neutral, matches) in [
            ("x264 -web", &[][..], false),
            ("x264 -web", &["web".to_owned()][..], true),
            ("x264 -webrip", &[][..], true),
            ("x264 -web-dl", &[][..], true),
            ("x264 -grp", &[][..], false),
        ] {
            let compiled = compile(&parse(q).unwrap());
            let mut clauses = prefilter::Clauses::default();
            let g = gate(&compiled, &mut clauses);
            assert!(matches!(g, Gate::Lacks(_)), "{q}: {g:?}");
            assert_eq!(
                doc.eval(&compiled, None, neutral),
                matches,
                "{q} {neutral:?}"
            );
            assert_eq!(
                doc.passes(g, &clauses.list, neutral),
                matches,
                "{q} {neutral:?}"
            );
        }
    }

    /// A join's compound is found after the word it sits at (`webdl`, at
    /// `web`, comes with `dl`): the nearness kept for it reaches back far
    /// enough, so the NEAR isn't turned away.
    #[test]
    fn nearness_reaches_back_for_compounds() {
        for (name, q) in [
            ("x a WEB-DL", "x NEAR/1 webdl"),
            ("x a b c d e f g WEB-DL", "x NEAR/7 webdl"),
            ("x a h.264", "x NEAR/1 h264"),
            ("x DD+", "x NEAR/1 \"dd+\""),
            // The joined word splits, so its compound comes two late.
            ("q m xYz-dl", "q NEAR/1 xyzdl"),
            ("q m aBcD-dl", "q NEAR/1 abcddl"),
            ("q m eAC-3", "q NEAR/1 eac3"),
        ] {
            let compiled = compile(&parse(q).unwrap());
            let terms =
                prefilter::NearTerms::of(std::iter::once(&compiled)).map(std::sync::Arc::new);
            let item = Item {
                hashes: &[[1; 20]],
                name,
                files: &[],
                content_type: ContentType::Video,
            };
            let doc = Doc::new(&item, None).with_near(terms.as_ref());
            assert!(doc.eval(&compiled, None, &[]), "{q} on {name}");
            assert_ne!(doc.check(&compiled, false), Tri::No, "{q} on {name}");
        }
    }

    /// A NEAR outside the rule set (an *Always allow* query, say) whose
    /// words are among the rule set's NEAR terms, in a pair no rule asks
    /// about, isn't turned away by the nearness.
    #[test]
    fn nearness_tells_only_of_pairs_asked() {
        let rules = compile(&parse("a NEAR/1 b").unwrap());
        let other = compile(&parse("b NEAR/1 c").unwrap());
        let terms =
            prefilter::NearTerms::of([&rules, &compile(&parse("c NEAR/1 d").unwrap())].into_iter())
                .map(std::sync::Arc::new);
        let item = Item {
            hashes: &[[1; 20]],
            name: "a x x x b c",
            files: &[],
            content_type: ContentType::Video,
        };
        let doc = Doc::new(&item, None).with_near(terms.as_ref());
        assert_eq!(doc.check(&rules, false), Tri::No);
        assert!(doc.eval(&other, None, &[]));
        assert_ne!(doc.check(&other, false), Tri::No);
    }

    /// Recording nearness stays in proportion to the name (§6): a name
    /// repeating NEAR terms four times as long takes about four times the
    /// steps.
    #[test]
    fn hostile_names_record_nearness_in_proportion() {
        let compiled = compile(&parse("1080p NEAR/8 x264 NEAR/8 web-dl").unwrap());
        let terms = prefilter::NearTerms::of(std::iter::once(&compiled)).map(std::sync::Arc::new);
        let steps = |n: usize| {
            let name = "1080p.x264.WEB-DL.1080p ".repeat(n);
            crate::work::counted(|| DocKeys::with_near(&name, &[], terms.as_ref())).1
        };
        let (small, big) = (steps(500), steps(2_000));
        assert!(
            big <= 5 * small,
            "{small} steps, then {big} on four times the name"
        );
    }

    /// Prefixes, fuzzy words and negations of words whose parts are all
    /// there read the torrent's distinct texts or its positions, so they
    /// too cost in proportion to a hostile name, repeating or not (§6).
    #[test]
    fn hostile_names_cost_in_proportion_for_every_shape() {
        // A word per position, all different, and one repeated.
        let distinct = |n: usize| (0..n).map(|i| format!("w{i}x ")).collect::<String>();
        let repeated = |n: usize| "web dl x264 ".repeat(n);
        for q in [
            "w9z*",
            "web*",
            "~w9zx",
            "~webdx",
            "x264 -web-dl",
            "-(web-dl)",
        ] {
            let compiled = compile(&parse(q).unwrap());
            for text in [&distinct as &dyn Fn(usize) -> String, &repeated] {
                let steps = |n: usize| {
                    let name = text(n);
                    let item = Item {
                        hashes: &[[1; 20]],
                        name: &name,
                        files: &[],
                        content_type: ContentType::Video,
                    };
                    crate::work::counted(|| Doc::new(&item, None).eval(&compiled, None, &[])).1
                };
                let (small, big) = (steps(500), steps(2_000));
                assert!(
                    big <= 5 * small.max(1),
                    "{q}: {small} steps, then {big} on four times the name"
                );
            }
        }
    }

    /// Words a phrase or NEAR test text repeats: single tokens, words of
    /// several, and their compound forms.
    fn near_word() -> impl Strategy<Value = &'static str> {
        prop::sample::select(vec![
            "a", "b", "x", "1080p", "1080", "p", "x264", "264", "web-dl", "webdl", "web", "dl",
            "dd+", "dd", "h.264", "5.1", "xYz-dl", "xyzdl", "yz", "aBcD-dl", "abcddl", "eAC-3",
            "eac3", "ac", "AAa-a", "aaa",
        ])
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]
        /// The indexed phrase and NEAR search answer as the scanning one
        /// before it did, on texts that repeat their words.
        #[test]
        fn indexed_search_agrees_with_the_scans(
            words in prop::collection::vec(near_word(), 0..60),
            seps in prop::collection::vec(prop::sample::select(vec![" ", ".", "-", "_", "  "]), 60),
            q in prop::collection::vec(near_word(), 2..4),
            slop in 1u32..7,
        ) {
            let text: String = words.iter().zip(&seps).map(|(w, s)| format!("{w}{s}")).collect();
            let t = fasttok::tokens(&text);
            let near = q.join(&format!(" NEAR/{slop} "));
            let (ws, sl) = near_of(&near);
            prop_assert_eq!(has_near(&t, &ws, sl), old::has_near(&t, &ws, sl), "{} on {:?}", near, text);
            let phrase = format!("\"{}\"", q.join(" "));
            let parts = phrase_of(&phrase);
            prop_assert_eq!(sequence(&t, &parts), old::sequence(&t, &parts), "{} on {:?}", phrase, text);
        }
    }

    #[test]
    fn distance() {
        let d = |a: &str, b: &str| edit_distance(a, &b.chars().collect::<Vec<_>>());
        assert_eq!(d("matrix", "matirx"), 2);
        assert_eq!(d("", "ab"), 2);
        assert_eq!(d("abc", "abc"), 0);
        assert_eq!(
            d(&"a".repeat(70), &"a".repeat(68)),
            2,
            "longer than the stack row"
        );
    }

    proptest! {
        /// Stopping early answers as the whole distance does.
        #[test]
        fn early_stop_agrees_with_the_distance(
            a in "[abc]{0,10}",
            b in "[abc]{0,10}",
            d in 0usize..4,
        ) {
            let b: Vec<char> = b.chars().collect();
            prop_assert_eq!(within_edits(&a, &b, d), edit_distance(&a, &b) <= d);
        }
    }

    proptest! {
        /// The length and character bounds never rule out a word within
        /// the distance.
        #[test]
        fn fuzzy_bounds_are_sound(
            a in "[a-c0-1]{0,8}|\\PC{0,6}",
            b in "[a-c0-1]{0,8}|\\PC{0,6}",
            distance in 0u8..4,
        ) {
            let exact = edit_distance(&a, &b.chars().collect::<Vec<_>>()) <= usize::from(distance);
            prop_assert_eq!(Spelled::new(&b).near(&a, distance), exact);
        }
    }

    /// Words a query is built from: the names' own words and others.
    fn word() -> impl Strategy<Value = String> {
        prop_oneof![
            prop::sample::select(vec![
                "show",
                "name",
                "s01",
                "s01e02",
                "e02",
                "1080p",
                "web",
                "dl",
                "web-dl",
                "webdl",
                "x265",
                "x",
                "265",
                "h.264",
                "h264",
                "264",
                "dd+",
                "dd",
                "5.1",
                "51",
                "group",
                "sample",
                "mkv",
                "srt",
                "en",
                "matrix",
                "the",
                "ddp5",
                "title",
                "mat",
                "showname",
                "ünïcode",
                "日本語",
            ])
            .prop_map(str::to_owned),
            "[a-z0-9]{1,6}",
        ]
    }

    fn field() -> impl Strategy<Value = &'static str> {
        prop::sample::select(vec!["", "", "", "name:", "path:", "title:"])
    }

    /// Random queries over the text, size, extension and file clauses.
    fn query() -> impl Strategy<Value = String> {
        let leaf = prop_oneof![
            (field(), word()).prop_map(|(f, w)| format!("{f}{w}")),
            (field(), word(), word()).prop_map(|(f, a, b)| format!("{f}\"{a} {b}\"")),
            (field(), word(), word(), word())
                .prop_map(|(f, a, b, c)| format!("{f}\"{a} {b} {c}\"")),
            (word(), word(), 1u32..4).prop_map(|(a, b, n)| format!("{a} NEAR/{n} {b}")),
            (field(), word(), word(), word(), 1u32..4)
                .prop_map(|(f, a, b, c, n)| format!("{f}{a} NEAR/{n} {f}{b} NEAR/{n} {f}{c}")),
            (field(), "[a-z0-9]{2,4}").prop_map(|(f, p)| format!("{f}{p}*")),
            "[a-z0-9]{3,7}".prop_map(|w| format!("~{w}")),
            (0u64..12).prop_map(|n| format!("size:>{n}GB")),
            (1u64..40).prop_map(|n| format!("files:<{n}")),
            prop::sample::select(vec!["ext:mkv", "ext:srt", "ext:exe", "ext:nfo"])
                .prop_map(str::to_owned),
            prop::sample::select(vec!["type:tv", "type:movie", "res:1080p", "group:group"])
                .prop_map(str::to_owned),
        ];
        leaf.prop_recursive(3, 12, 3, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 2..4).prop_map(|v| v.join(" ")),
                prop::collection::vec(inner.clone(), 2..4)
                    .prop_map(|v| format!("({})", v.join(" | "))),
                inner.clone().prop_map(|q| format!("-({q})")),
                prop::collection::vec(inner, 1..3).prop_map(|v| format!("file:({})", v.join(" "))),
            ]
        })
    }

    fn torrent() -> impl Strategy<Value = (String, Vec<(String, u64)>)> {
        let words = prop::collection::vec(
            prop_oneof![
                prop::sample::select(vec![
                    "Show",
                    "Name",
                    "S01",
                    "S01E02",
                    "1080p",
                    "WEB-DL",
                    "DD+5.1",
                    "x265",
                    "H.264",
                    "GROUP",
                    "Sample",
                    "The",
                    "Matrix",
                    "ShowName",
                    "Ünïcode",
                    "日本語",
                ])
                .prop_map(str::to_owned),
                "[A-Za-z0-9]{1,5}",
            ],
            1..8,
        );
        let sep = prop::sample::select(vec![".", " ", "-", "_", "."]);
        let text = (words, prop::collection::vec(sep, 8)).prop_map(|(w, s)| {
            w.iter()
                .zip(s)
                .map(|(w, s)| format!("{w}{s}"))
                .collect::<String>()
        });
        let ext = prop::sample::select(vec!["mkv", "srt", "nfo", "exe", "mkv"]);
        let file = (
            prop::collection::vec(text.clone(), 1..3),
            ext,
            0u64..(16u64 << 30),
        )
            .prop_map(|(segs, ext, size)| (format!("{}.{ext}", segs.join("/")), size));
        (text, prop::collection::vec(file, 0..6))
    }

    /// Whether `node` lets a torrent of these files through.
    fn released(node: &Node, name: &str, f: &[FileInfo], flags: i64) -> bool {
        let class = classify(name, f);
        let facts = Facts {
            class: &class,
            size: 1,
            piece_len: 1 << 20,
            flags,
            discovered_at: 0,
            now: 0,
        };
        let item = Item {
            hashes: &[[1; 20]],
            name,
            files: f,
            content_type: class.content_type,
        };
        Doc::new(&item, Some(&facts)).releases(node)
    }

    /// Titles, years and quality come from the files where the name says
    /// nothing: over every pair of files that name them, a second file
    /// never undoes what the first let through.
    #[test]
    fn a_second_file_never_undoes_what_the_first_released() {
        let files = [
            "Show.S01E02.2019.1080p.x265-GROUP.mkv",
            "The.Matrix.1999.2160p.H264-OTHER.mkv",
            "Another.S02E05.720p.mkv",
            "Sample/show.sample.mkv",
            "setup.exe",
        ];
        let mut some = 0;
        for q in [
            "title:show",
            "year:2019",
            "res:1080p",
            "codec:x265",
            "group:group",
            "s:1",
            "e:2",
            "type:tv",
            "type:movie",
            "cat:video>60%",
            "largest:<2MB",
            "files:1",
            "size:<2MB",
            "junk:<50",
            "has:sample",
            "path:show",
            "show",
            "ext:mkv",
            "-ext:exe",
            "-path:setup",
            "-title:matrix",
            "-res:2160p",
            "-file:(ext:exe)",
            "file:(ext:mkv -path:matrix)",
        ] {
            let node = parse(q).unwrap();
            for a in files {
                for b in files {
                    for size in [1, 4 << 30] {
                        let file = |p: &str, size| {
                            FileInfo::new(p.split('/').map(str::to_owned).collect(), size)
                        };
                        let f = [file(a, 1 << 20), file(b, size)];
                        if released(
                            &node,
                            "video",
                            &f[..1],
                            lodestar_store::flags::FILES_PARTIAL,
                        ) {
                            some += 1;
                            assert!(released(&node, "video", &f, 0), "{q}: {a} then {b}");
                        }
                    }
                }
            }
        }
        assert!(some > 100, "{some}");
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4000))]
        /// A query that lets a torrent through on part of its files, and
        /// doesn't wait for the rest, does so on all of them too.
        #[test]
        fn more_files_never_undo_what_doesnt_wait(
            q in query(),
            (name, paths) in torrent(),
            listed in 0usize..6,
        ) {
            let Ok(node) = parse(&q) else { return Ok(()) };
            let f: Vec<FileInfo> = paths
                .iter()
                .map(|(p, s)| FileInfo::new(p.split('/').map(str::to_owned).collect(), *s))
                .collect();
            let released = |f: &[FileInfo], flags| released(&node, &name, f, flags);
            let part = &f[..listed.min(f.len())];
            if released(part, lodestar_store::flags::FILES_PARTIAL) {
                prop_assert!(f.is_empty() || released(&f, 0), "{} on {:?} {:?} of {:?}", q, name, part, paths);
            }
        }

        /// The compiled match, with its cheap check, agrees with the
        /// previous matcher on any query and torrent, the cheap check
        /// alone never contradicts the full match, and the query's gate
        /// turns it away only where the cheap check says no.
        #[test]
        fn agrees_with_the_reference(
            q in query(),
            (name, paths) in torrent(),
            neutral in any::<bool>(),
            padding in prop::collection::vec((any::<bool>(), any::<bool>()), 6),
            stated in 0u64..(64u64 << 30),
            partial in any::<bool>(),
        ) {
            let Ok(node) = parse(&q) else { return Ok(()) };
            let f: Vec<FileInfo> = paths
                .iter()
                .zip(padding)
                .map(|((p, s), (claims, counts))| {
                    let mut f = FileInfo::new(p.split('/').map(str::to_owned).collect(), *s);
                    f.claims_padding = claims;
                    f.padding = claims && counts;
                    f
                })
                .collect();
            let class = classify(&name, &f);
            let facts = Facts {
                class: &class,
                size: stated,
                piece_len: 1 << 20,
                flags: if partial { lodestar_store::flags::FILES_PARTIAL } else { 0 },
                discovered_at: 0,
                now: 0,
            };
            let item = Item { hashes: &[[1; 20]], name: &name, files: &f, content_type: class.content_type };
            let neutral: Vec<String> = if neutral { ["web", "1080p", "x265", "show", "webdl"].iter().map(|w| neutral_key(w)).collect() } else { vec![] };
            let doc = Doc::new(&item, Some(&facts));
            let compiled = compile(&node);
            let full = doc.eval(&compiled, None, &neutral);
            prop_assert_eq!(full, reference::matches(&item, Some(&facts), &node, &neutral), "{} on {:?} {:?}", q, name, paths);
            match doc.check(&compiled, false) {
                Tri::No => prop_assert!(!full, "check said no: {} on {:?} {:?}", q, name, paths),
                Tri::Yes => prop_assert!(full, "check said yes: {} on {:?} {:?}", q, name, paths),
                Tri::Maybe => {}
            }
            prop_assert_eq!(doc.matches_compiled(&compiled, &neutral), full);
            // A gate turns a rule away only where the full match must.
            let mut clauses = prefilter::Clauses::default();
            let g = gate(&compiled, &mut clauses);
            if !doc.passes(g, &clauses.list, &neutral) {
                prop_assert!(!full, "gate {:?}: {} on {:?} {:?}", g, q, name, paths);
            }
        }
    }
}
