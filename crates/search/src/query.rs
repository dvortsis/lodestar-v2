//! The query language (architecture §8): a hand-written parser from text
//! to an AST, and back. The AST is what the API takes and the UI builder
//! edits (as JSON), so text ↔ AST round-trips losslessly.
//!
//! ```text
//! dark knight          all words        "dark knight"      phrase
//! dark NEAR/5 knight   proximity        batman | joker     either (also OR)
//! (a | b) c            grouping         -cam  !cam         not
//! comput*              prefix           ~knigth            fuzzy (1–2 edits)
//! name:  path:  title:  field scope      ext:mkv,mp4        any of
//! size:>4GB  size:700MB..1.5GB  files:>=10  largest:>2GB  piece:16MB
//! discovered:<7d  discovered:2026-01-01..2026-03-31  age:<6h
//! private:no  v2:yes  hash:<40 hex>  (or a bare hash or magnet link)
//! type:movie,tv  res:4k  hdr:dv  codec:x265  audio:atmos  lang:fr
//! group:ntb  has:nfo  resolved:files  ambiguous:yes
//! verified:no  verified:imported  source:nyaa,dht  network:bt  (§18.6)
//! year:2019..2021  s:2  e:5  junk:<20  cat:video>=80%  bytes:video>90%
//! file:(ext:flac size:>50MB)  file:"dark knight"   one file matching all
//! file:(ext:jpg)       any file, hidden or uncovered ones too (as ext:)
//! seeders:>=5  leechers:>0  trackers:>=3  dht:>100  seen:<24h
//! time:22:00..02:00    discovered at that time of day (user's zone)
//! ```
//!
//! Keyword values are normalised as the release parser reads them
//! (`codec:x265` is `codec:h265`, `res:4k` is `res:2160p`), so the AST
//! holds what the index holds. A field that needs a later milestone
//! ([`FieldKind::Later`]) parses to a clear "not available yet" error
//! rather than being ignored.
//! Input is untrusted: length, clause count and nesting are bounded.
//!
//! **Unverified items are hidden by default** (§18.6): a search adds
//! `verified:yes,imported` unless the query names `verified:` itself
//! ([`Node::without_unverified`]); `verified:yes,imported,no` shows all
//! three.

use std::fmt::{self, Write as _};

use serde::{Deserialize, Serialize};

/// Longest query accepted, in bytes.
pub const MAX_QUERY_BYTES: usize = 2048;
/// Most leaf clauses in one query.
pub const MAX_CLAUSES: usize = 64;
/// Deepest parenthesis nesting.
pub const MAX_DEPTH: usize = 16;
/// `/…/` clauses one query may hold (RX-1, security review S8-10): each
/// verifies stored names, so the cap bounds a search's regex work and
/// what its lease keeps. Checked again at compile time
/// ([`crate::compile`]), since a stored node may not come from here.
pub const MAX_REGEX_CLAUSES: usize = 4;
/// [`ParseError::reason`] for a query over [`MAX_REGEX_CLAUSES`].
pub const REGEX_TOO_MANY: &str = "regex_too_many";
const MAX_NEAR: u32 = 50;
/// Most words in one NEAR chain.
pub const MAX_NEAR_WORDS: usize = 16;
/// Most positions one phrase, word or NEAR chain keeps when it's compiled,
/// and the most a typed one may hold.
pub const MAX_PHRASE_POSITIONS: usize = 32;
/// Most positions a query's phrases, words and NEAR chains keep in all
/// when it's compiled, and the most a typed query's may hold.
pub const MAX_QUERY_PHRASE_POSITIONS: usize = 128;

/// How `size:` and `largest:` read `KB`, `MB`, `GB` and `TB` (§10.12, UI
/// review U12). The caller picks it by where the text comes from; there
/// is no global.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum Units {
    /// Stored query text (filter rules, `unless` queries, allow entries,
    /// overrides, packs): `KB`/`MB`/`GB`/`TB` count in 1,024s, as every
    /// release has read them. The default, so no stored caller changes.
    #[default]
    Stored,
    /// Text the user types now (the query bar, typed facet values,
    /// natural phrasing, `/search?q=`): `KB`/`MB`/`GB`/`TB` count in
    /// 1,000s and `KiB`/`MiB`/`GiB`/`TiB` in 1,024s, on `size:` and
    /// `largest:` only. Single letters (`1.5G`), bytes and `piece:` read
    /// as stored.
    Typed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextField {
    /// Name and file paths.
    Any,
    Name,
    Path,
    /// The effective title and alternative titles (§6).
    Title,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NumField {
    Size,
    Files,
    Largest,
    Piece,
    /// Release year (any year of a span).
    Year,
    /// Season number (any season of a pack).
    Season,
    /// Episode number (any episode of a range, absolute numbers too).
    Episode,
    /// Junk score, 0–100.
    Junk,
    /// Swarm health (§7 hot columns): seeders, the most any reporting
    /// tracker gave (or the DHT estimate when none reports).
    Seeders,
    Leechers,
    /// Trackers reporting the hash when scraped.
    Trackers,
    /// The DHT swarm estimate (BEP 33).
    Dht,
}

impl NumField {
    /// Whether [`Units::Typed`] reads this field's `KB`/`MB`/`GB`/`TB` in
    /// 1,000s: `size:` and `largest:`. `piece:` stays 1,024-based, since
    /// piece lengths are powers of two (`piece:16MB` is 16 MiB).
    pub fn reads_typed_units(self) -> bool {
        matches!(self, NumField::Size | NumField::Largest)
    }

    /// Whether the field is one value per torrent in a fast column, so a
    /// range on it can be checked in the collector. Years, seasons and
    /// episodes are multi-valued and live in the inverted index.
    pub(crate) fn is_fast(self) -> bool {
        !matches!(self, NumField::Year | NumField::Season | NumField::Episode) && !self.is_hot()
    }

    /// Whether the field is a hot column (§7): swarm stats that change
    /// without re-indexing, read by torrent id.
    pub(crate) fn is_hot(self) -> bool {
        matches!(
            self,
            NumField::Seeders | NumField::Leechers | NumField::Trackers | NumField::Dht
        )
    }

    /// Counted in plain numbers rather than bytes.
    pub(crate) fn is_count(self) -> bool {
        !matches!(self, NumField::Size | NumField::Largest | NumField::Piece)
    }
}

/// Keyword facets from enrichment (§6), one term each in the `tag`
/// field as `key:value`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagKey {
    Type,
    Res,
    Hdr,
    Codec,
    Audio,
    Lang,
    Group,
    Has,
    Resolved,
    /// What an adult torrent would otherwise be (§20.9).
    Adult,
    /// External ids from identification answers (ENR-11), one per scheme
    /// of `lodestar_store::claims::ENRICHMENT_SCHEMES`, values in
    /// [`id_value`]'s form.
    Imdb,
    Tmdb,
    Tvdb,
    Anidb,
    Anilist,
    Mbid,
    Olid,
    Igdb,
    Discogs,
    Steam,
    Wikidata,
}

impl TagKey {
    pub fn as_str(self) -> &'static str {
        match self {
            TagKey::Type => "type",
            TagKey::Res => "res",
            TagKey::Hdr => "hdr",
            TagKey::Codec => "codec",
            TagKey::Audio => "audio",
            TagKey::Lang => "lang",
            TagKey::Group => "group",
            TagKey::Has => "has",
            TagKey::Resolved => "resolved",
            TagKey::Adult => "adult",
            TagKey::Imdb => "imdb",
            TagKey::Tmdb => "tmdb",
            TagKey::Tvdb => "tvdb",
            TagKey::Anidb => "anidb",
            TagKey::Anilist => "anilist",
            TagKey::Mbid => "mbid",
            TagKey::Olid => "olid",
            TagKey::Igdb => "igdb",
            TagKey::Discogs => "discogs",
            TagKey::Steam => "steam",
            TagKey::Wikidata => "wikidata",
        }
    }

    /// The external-id keys (ENR-11), one per enrichment scheme; each
    /// key's [`TagKey::as_str`] is its scheme.
    pub const IDS: [TagKey; 11] = [
        TagKey::Imdb,
        TagKey::Tmdb,
        TagKey::Tvdb,
        TagKey::Anidb,
        TagKey::Anilist,
        TagKey::Mbid,
        TagKey::Olid,
        TagKey::Igdb,
        TagKey::Discogs,
        TagKey::Steam,
        TagKey::Wikidata,
    ];

    /// Whether this is an external-id key ([`TagKey::IDS`]).
    pub fn is_id(self) -> bool {
        TagKey::IDS.contains(&self)
    }

    /// The external-id key for `scheme`, if it's an enrichment scheme.
    pub fn id(scheme: &str) -> Option<TagKey> {
        TagKey::IDS.into_iter().find(|k| k.as_str() == scheme)
    }
}

/// Whether an item has verified metadata (§18.5, §18.6): a stored
/// torrent whose info dict was hashed to its key is `yes`, an item known
/// only from a source's claims `no`, and a stored torrent whose metadata
/// came from another indexer's database and was never hashed here
/// `imported` (X-import-verified-no). `yes` and `imported` are shown by
/// default ([`Verified::SHOWN`]); `no` is hidden unless asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verified {
    Yes,
    No,
    Imported,
}

impl Verified {
    /// Every value, in the order a document's field can hold one.
    pub const ALL: [Verified; 3] = [Verified::Yes, Verified::No, Verified::Imported];
    /// What a search shows unless the query names `verified:`
    /// ([`Node::without_unverified`]): everything but the unverified tier.
    pub const SHOWN: [Verified; 2] = [Verified::Yes, Verified::Imported];

    pub fn as_str(self) -> &'static str {
        match self {
            Verified::Yes => "yes",
            Verified::No => "no",
            Verified::Imported => "imported",
        }
    }

    fn from_name(s: &str) -> Option<Verified> {
        match s {
            "yes" | "true" | "1" => Some(Verified::Yes),
            "no" | "false" | "0" => Some(Verified::No),
            "imported" => Some(Verified::Imported),
            _ => None,
        }
    }
}

/// A network tier (§18.6). The set is closed: every item is on exactly
/// one, and the names are the index's terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Network {
    /// Clearnet BitTorrent: everything the crawler and the v0.6 sources
    /// store.
    #[serde(rename = "bt")]
    Bt,
    #[serde(rename = "bt-i2p")]
    BtI2p,
    #[serde(rename = "ed2k")]
    Ed2k,
    #[serde(rename = "ipfs")]
    Ipfs,
    #[serde(rename = "usenet")]
    Usenet,
}

impl Network {
    pub const ALL: [Network; 5] = [
        Network::Bt,
        Network::BtI2p,
        Network::Ed2k,
        Network::Ipfs,
        Network::Usenet,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Network::Bt => "bt",
            Network::BtI2p => "bt-i2p",
            Network::Ed2k => "ed2k",
            Network::Ipfs => "ipfs",
            Network::Usenet => "usenet",
        }
    }

    pub fn from_name(s: &str) -> Option<Network> {
        Network::ALL.into_iter().find(|n| n.as_str() == s)
    }
}

/// Longest `source:` value: a plugin's manifest id, lowercased.
pub const MAX_SOURCE_BYTES: usize = 32;

/// A `source:` value as the index holds it: a plugin's manifest id,
/// lowercased, of ASCII letters, digits, `.`, `_` and `-`, starting with
/// a letter or digit, at most [`MAX_SOURCE_BYTES`] bytes. `None` when it
/// can't be one. The indexer writes only names this accepts
/// ([`crate::doc::source_term`]).
pub fn source_value(v: &str) -> Option<String> {
    let lower = v.to_ascii_lowercase();
    let ok = !lower.is_empty()
        && lower.len() <= MAX_SOURCE_BYTES
        && lower.as_bytes()[0].is_ascii_alphanumeric()
        && lower
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b));
    ok.then_some(lower)
}

/// How a `cat:`/`bytes:` share is measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareBy {
    /// Share of the files.
    Count,
    /// Share of the bytes.
    Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateField {
    Discovered,
    /// Last DHT activity (a hot column).
    Seen,
}

impl DateField {
    fn name(self) -> &'static str {
        match self {
            DateField::Discovered => "discovered",
            DateField::Seen => "seen",
        }
    }
}

/// One end of a date range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    /// Seconds before the time of the search (saved searches stay
    /// relative).
    Ago(i64),
    /// A unix time.
    At(i64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Node {
    /// Matches everything (an empty query: browse).
    All,
    And {
        of: Vec<Node>,
    },
    Or {
        of: Vec<Node>,
    },
    Not {
        of: Box<Node>,
    },
    /// A word, tokenized when compiled.
    Word {
        field: TextField,
        word: String,
    },
    Phrase {
        field: TextField,
        text: String,
    },
    Near {
        field: TextField,
        words: Vec<String>,
        slop: u32,
    },
    Prefix {
        field: TextField,
        prefix: String,
    },
    Fuzzy {
        field: TextField,
        word: String,
        distance: u8,
    },
    /// Inclusive bounds.
    Range {
        field: NumField,
        lo: Option<u64>,
        hi: Option<u64>,
    },
    /// Inclusive bounds.
    Date {
        field: DateField,
        from: Option<When>,
        to: Option<When>,
    },
    /// File extensions; matches any.
    Ext {
        any: Vec<String>,
    },
    Flag {
        name: String,
        value: bool,
    },
    /// 40 lowercase hex digits.
    Hash {
        hash: String,
    },
    /// `sig:` (§6 "Grouping/dedup"): torrents with this payload
    /// signature, as [`SIG_DIGITS`] lowercase hex digits; or, as the 40
    /// of an info hash, those with the same payload as that torrent,
    /// itself included.
    Sig {
        sig: String,
    },
    /// A keyword facet; matches any of the values.
    Tag {
        key: TagKey,
        any: Vec<String>,
    },
    /// `verified:` (§18.6); matches any of the values.
    Verified {
        any: Vec<Verified>,
    },
    /// `source:`, by plugin id ([`source_value`]); matches any. An id no
    /// source has matches nothing.
    Source {
        any: Vec<String>,
    },
    /// `network:` (§18.6); matches any.
    Network {
        any: Vec<Network>,
    },
    /// Torrents with at least one file matching every clause of `of`
    /// (words, phrases, `name:`, `path:`, `ext:`, `size:`), answered by
    /// the file index.
    File {
        of: Box<Node>,
    },
    /// A category's share of the files or bytes, inclusive percentages.
    Share {
        by: ShareBy,
        /// A category name (`video`, `software`, …).
        cat: String,
        lo: u8,
        hi: u8,
    },
    /// The time of day a torrent was discovered, in minutes after
    /// midnight, inclusive; `from > to` wraps past midnight (`22:00..02:00`).
    /// The AST has no time zone: the search applies the user's offset.
    TimeOfDay {
        from: u16,
        to: u16,
    },
    /// Torrents with an id of at most `max`: what the store serves while
    /// its core gate is set (`lodestar_store::CORE_GATE_KEY`). Only the
    /// search the server builds holds it: never parsed, never saved (it
    /// neither serializes nor deserializes), and rendered as text the
    /// parser refuses.
    #[serde(skip)]
    IdAtMost {
        max: u64,
    },
    /// `/…/` or `name:/…/` (§8): names the pattern matches anywhere, as
    /// [`crate::regex`] parses it (case-insensitive unless `(?-i)`). The
    /// pattern is checked when parsed and again when compiled, since a
    /// stored query may come from elsewhere.
    Regex {
        pattern: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParseError {
    pub message: String,
    /// The stable reason code when the error has one: a refused `/…/`
    /// pattern's (`regex_syntax`, …) or [`REGEX_TOO_MANY`]. The API
    /// sends it as the error's `reason`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// Byte range in the query text.
    pub start: usize,
    pub end: usize,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (at {}..{})", self.message, self.start, self.end)
    }
}

impl std::error::Error for ParseError {}

fn err<T>(message: impl Into<String>, start: usize, end: usize) -> Result<T, ParseError> {
    Err(ParseError {
        reason: None,
        message: message.into(),
        start,
        end,
    })
}

// ---- fields ----------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldKind {
    Text(TextField),
    Num(NumField),
    Date(DateField),
    Ext,
    Flag(&'static str),
    Hash,
    Magnet,
    Tag(TagKey),
    Verified,
    Source,
    Network,
    Share(ShareBy),
    File,
    TimeOfDay,
    Sig,
    /// Known, but needs a later milestone. None is today (`sig:` was the
    /// last, GS-0); kept so the next announced field has its error.
    #[expect(
        dead_code,
        reason = "no field is announced ahead of its milestone today"
    )]
    Later(&'static str),
}

pub(crate) const FIELDS: &[(&str, FieldKind)] = &[
    ("name", FieldKind::Text(TextField::Name)),
    ("path", FieldKind::Text(TextField::Path)),
    ("size", FieldKind::Num(NumField::Size)),
    ("files", FieldKind::Num(NumField::Files)),
    ("largest", FieldKind::Num(NumField::Largest)),
    ("piece", FieldKind::Num(NumField::Piece)),
    ("discovered", FieldKind::Date(DateField::Discovered)),
    ("age", FieldKind::Date(DateField::Discovered)),
    ("ext", FieldKind::Ext),
    ("private", FieldKind::Flag("private")),
    ("v2", FieldKind::Flag("v2")),
    ("hybrid", FieldKind::Flag("hybrid")),
    ("imported", FieldKind::Flag("imported")),
    ("backfill", FieldKind::Flag("backfill")),
    ("partial", FieldKind::Flag("files_partial")),
    ("hash", FieldKind::Hash),
    ("magnet", FieldKind::Magnet),
    ("title", FieldKind::Text(TextField::Title)),
    ("type", FieldKind::Tag(TagKey::Type)),
    ("res", FieldKind::Tag(TagKey::Res)),
    ("hdr", FieldKind::Tag(TagKey::Hdr)),
    ("codec", FieldKind::Tag(TagKey::Codec)),
    ("audio", FieldKind::Tag(TagKey::Audio)),
    ("lang", FieldKind::Tag(TagKey::Lang)),
    ("group", FieldKind::Tag(TagKey::Group)),
    ("has", FieldKind::Tag(TagKey::Has)),
    ("resolved", FieldKind::Tag(TagKey::Resolved)),
    ("adult", FieldKind::Tag(TagKey::Adult)),
    // External ids from identification answers (ENR-11).
    ("imdb", FieldKind::Tag(TagKey::Imdb)),
    ("tmdb", FieldKind::Tag(TagKey::Tmdb)),
    ("tvdb", FieldKind::Tag(TagKey::Tvdb)),
    ("anidb", FieldKind::Tag(TagKey::Anidb)),
    ("anilist", FieldKind::Tag(TagKey::Anilist)),
    ("mbid", FieldKind::Tag(TagKey::Mbid)),
    ("olid", FieldKind::Tag(TagKey::Olid)),
    ("igdb", FieldKind::Tag(TagKey::Igdb)),
    ("discogs", FieldKind::Tag(TagKey::Discogs)),
    ("steam", FieldKind::Tag(TagKey::Steam)),
    ("wikidata", FieldKind::Tag(TagKey::Wikidata)),
    ("ambiguous", FieldKind::Flag("ambiguous")),
    // Content filtering (§20.3).
    ("hidden", FieldKind::Flag("hidden")),
    ("demoted", FieldKind::Flag("demoted")),
    ("flagged", FieldKind::Flag("flagged")),
    ("year", FieldKind::Num(NumField::Year)),
    ("s", FieldKind::Num(NumField::Season)),
    ("e", FieldKind::Num(NumField::Episode)),
    ("junk", FieldKind::Num(NumField::Junk)),
    ("cat", FieldKind::Share(ShareBy::Count)),
    ("bytes", FieldKind::Share(ShareBy::Bytes)),
    ("file", FieldKind::File),
    ("sig", FieldKind::Sig),
    ("seeders", FieldKind::Num(NumField::Seeders)),
    ("leechers", FieldKind::Num(NumField::Leechers)),
    ("trackers", FieldKind::Num(NumField::Trackers)),
    ("dht", FieldKind::Num(NumField::Dht)),
    ("seen", FieldKind::Date(DateField::Seen)),
    ("time", FieldKind::TimeOfDay),
    // Provenance (§18.6).
    ("verified", FieldKind::Verified),
    ("source", FieldKind::Source),
    ("network", FieldKind::Network),
];

pub(crate) fn field(name: &str) -> Option<FieldKind> {
    FIELDS.iter().find(|(n, _)| *n == name).map(|(_, k)| *k)
}

pub(crate) fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != *cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// A known field one typo away, for "did you mean".
pub(crate) fn near_field(name: &str) -> Option<&'static str> {
    if name.len() < 3 {
        return None;
    }
    FIELDS
        .iter()
        .map(|(n, _)| *n)
        .filter(|n| n.len() >= 3)
        .find(|n| edit_distance(name, n) <= 1)
}

// ---- lexer -----------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Lex {
    LParen,
    RParen,
    Or,
    And,
    Near(u32),
    Not,
    Quoted(String),
    /// `name:` followed by its raw value (possibly empty).
    Field(String, String),
    Word(String),
    /// `/…/` or `name:/…/`: the pattern, `\/` unescaped.
    Regex(String),
}

#[derive(Debug, Clone)]
struct Spanned {
    lex: Lex,
    start: usize,
    end: usize,
}

pub(crate) fn is_field_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 16
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn lex(q: &str) -> Result<Vec<Spanned>, ParseError> {
    let b = q.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let push = |out: &mut Vec<Spanned>, lex, start, end| out.push(Spanned { lex, start, end });
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        // `/…/` or `name:/…/`, when the slashes delimit one (see
        // [`regex_literal`]); otherwise the text lexes as a word below.
        let regex = match c {
            b'/' => regex_literal(q, i)?,
            b'n' if q[i..].starts_with(REGEX_FIELD) => regex_literal(q, i + REGEX_FIELD.len() - 1)?,
            _ => None,
        };
        if let Some((pattern, end)) = regex {
            push(&mut out, Lex::Regex(pattern), start, end);
            i = end;
            continue;
        }
        match c {
            b'(' => {
                push(&mut out, Lex::LParen, i, i + 1);
                i += 1;
            }
            b')' => {
                push(&mut out, Lex::RParen, i, i + 1);
                i += 1;
            }
            b'|' => {
                push(&mut out, Lex::Or, i, i + 1);
                i += 1;
            }
            b'"' => {
                let close = q[i + 1..].find('"').map(|p| i + 1 + p);
                let Some(close) = close else {
                    return err("unclosed quote", i, q.len());
                };
                push(
                    &mut out,
                    Lex::Quoted(q[i + 1..close].to_string()),
                    i,
                    close + 1,
                );
                i = close + 1;
            }
            // Negation only when a term follows; `-` alone or before `)`
            // is just a word.
            b'-' | b'!'
                if b.get(i + 1)
                    .is_some_and(|n| !n.is_ascii_whitespace() && !matches!(n, b')' | b'|')) =>
            {
                push(&mut out, Lex::Not, i, i + 1);
                i += 1;
            }
            _ => {
                // A word runs to whitespace, a parenthesis, a quote or `|`.
                let mut end = i;
                while end < b.len()
                    && !b[end].is_ascii_whitespace()
                    && !matches!(b[end], b'(' | b')' | b'"' | b'|')
                {
                    end += 1;
                }
                let word = &q[i..end];
                // Field names are lowercase; `Name:/x/` would otherwise
                // search for the word "Name:/x/" while looking like a
                // pattern.
                if word
                    .get(..REGEX_FIELD.len())
                    .is_some_and(|p| p.eq_ignore_ascii_case(REGEX_FIELD) && p != REGEX_FIELD)
                {
                    return err(
                        "write name:/…/ in lowercase for a /regex/",
                        start,
                        start + REGEX_FIELD.len() - 1,
                    );
                }
                let lex = match word {
                    "OR" => Lex::Or,
                    "AND" => Lex::And,
                    "NEAR" => Lex::Near(5),
                    w if w.starts_with("NEAR/") => {
                        let n: u32 = w[5..]
                            .parse()
                            .ok()
                            .filter(|n| (1..=MAX_NEAR).contains(n))
                            .map_or_else(
                                || err(format!("NEAR distance must be 1–{MAX_NEAR}"), start, end),
                                Ok,
                            )?;
                        Lex::Near(n)
                    }
                    w => match w.split_once(':') {
                        Some((name, value)) if is_field_name(name) => {
                            if field(name).is_some() {
                                Lex::Field(name.to_string(), value.to_string())
                            } else if let Some(near) = near_field(name) {
                                return err(
                                    format!("unknown field {name}: (did you mean {near}:?)"),
                                    start,
                                    start + name.len() + 1,
                                );
                            } else {
                                Lex::Word(w.to_string())
                            }
                        }
                        _ => Lex::Word(w.to_string()),
                    },
                };
                push(&mut out, lex, start, end);
                i = end;
            }
        }
    }
    Ok(out)
}

/// `name:` with a regex value.
const REGEX_FIELD: &str = "name:/";

/// The regex literal whose opening `/` is at byte `open`: everything up
/// to the next `/` not escaped by a backslash, which the pattern can't
/// hold otherwise (`\/` becomes `/` and `\"` a quote; any other escape
/// stays, for the regex parser). Returns the pattern and the byte after
/// the closing `/`.
///
/// `None` when the slashes don't delimit a pattern, and the text is plain
/// words instead (`tv / movies / 1080p`, `/usr/bin`, `/usr`, a lone `/`):
/// the opening `/` is followed by whitespace, `)` or the end; the closing
/// one by anything that doesn't end a word (whitespace, a parenthesis, a
/// quote, `|`, the end); or there's no closing one. The rule: a plain word
/// never renders as a pattern, so a pattern starts and ends exactly where
/// a word could (`/or/` before `(` would otherwise come back as one). A
/// bare `"` before the closing `/` makes it words too: a phrase's text is
/// rewritten when rendered (its whitespace becomes single spaces), so a
/// slash inside one could otherwise close a pattern only after a round
/// trip. A literal that delimits but is empty (`//`) is an error.
fn regex_literal(q: &str, open: usize) -> Result<Option<(String, usize)>, ParseError> {
    // What ends a word, as the lexer splits them (whitespace is ASCII
    // only): a pattern starts and ends exactly where a word could.
    let ends_word = |b: Option<&u8>| {
        b.is_none_or(|n| n.is_ascii_whitespace() || matches!(n, b'(' | b')' | b'"' | b'|'))
    };
    // A pattern may start with `(` or `|` (`/(720|1080)p/`), not with
    // whitespace or `)`, which no pattern can; a `/` at the very end, or
    // closing a group (`(x /)`), is a word too.
    if q.as_bytes()
        .get(open + 1)
        .is_none_or(|n| n.is_ascii_whitespace() || *n == b')')
    {
        return Ok(None);
    }
    let mut pattern = String::new();
    let mut chars = q[open + 1..].char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '/' => {
                let end = open + 1 + at + 1;
                if !ends_word(q.as_bytes().get(end)) {
                    return Ok(None);
                }
                if pattern.is_empty() {
                    return err("empty regex", open, end);
                }
                return Ok(Some((pattern, end)));
            }
            // A quote is written `\"` in a pattern: a bare one ends the
            // scan, so a slash before a phrase stays a word whatever the
            // phrase holds (its text is rewritten when rendered).
            '"' => return Ok(None),
            '\\' => match chars.next() {
                Some((_, '/')) => pattern.push('/'),
                Some((_, '"')) => pattern.push('"'),
                Some((_, next)) => {
                    pattern.push('\\');
                    pattern.push(next);
                }
                None => pattern.push('\\'),
            },
            c => pattern.push(c),
        }
    }
    // Unclosed: plain words (`/usr`, `movies /2023`), as an unclosed
    // pattern never is one.
    Ok(None)
}

/// A regex leaf: the pattern checked under [`crate::regex`]'s limits,
/// a refusal reported at the literal with its stable code.
fn regex_node(pattern: String, start: usize, end: usize) -> Result<Node, ParseError> {
    match crate::regex::parse(&pattern) {
        Ok(_) => Ok(Node::Regex { pattern }),
        Err(e) => Err(ParseError {
            reason: Some(e.reason.code()),
            message: format!("regex: {e}"),
            start,
            end,
        }),
    }
}

// ---- parser ----------------------------------------------------------------

struct Parser<'a> {
    toks: Vec<Spanned>,
    pos: usize,
    leaves: usize,
    /// `/…/` clauses so far ([`MAX_REGEX_CLAUSES`]).
    regexes: usize,
    depth: usize,
    text: &'a str,
    units: Units,
}

/// Parses stored query text ([`Units::Stored`]). An empty query is
/// [`Node::All`].
pub fn parse(text: &str) -> Result<Node, ParseError> {
    parse_with(text, Units::Stored)
}

/// Parses a query with the given reading of size units. An empty query
/// is [`Node::All`].
pub fn parse_with(text: &str, units: Units) -> Result<Node, ParseError> {
    if text.len() > MAX_QUERY_BYTES {
        return err(
            format!("query longer than {MAX_QUERY_BYTES} bytes"),
            MAX_QUERY_BYTES,
            text.len(),
        );
    }
    let toks = lex(text)?;
    if toks.is_empty() {
        return Ok(Node::All);
    }
    let mut p = Parser {
        toks,
        pos: 0,
        leaves: 0,
        regexes: 0,
        depth: 0,
        text,
        units,
    };
    let node = p.or()?;
    if let Some(t) = p.toks.get(p.pos) {
        return err("unexpected ')'", t.start, t.end);
    }
    if units == Units::Typed
        && let Err(message) = phrase_positions(&node, &mut 0)
    {
        return err(message, 0, text.len());
    }
    Ok(node)
}

/// Checks a typed query's phrases, words and NEAR chains against what
/// compiling keeps ([`MAX_PHRASE_POSITIONS`] each,
/// [`MAX_QUERY_PHRASE_POSITIONS`] in all), so a typed query is refused
/// rather than cut short. Stored text isn't checked: it's never refused
/// for this, and compiling keeps its first positions.
fn phrase_positions(node: &Node, total: &mut usize) -> Result<(), String> {
    match node {
        Node::And { of } | Node::Or { of } => {
            of.iter().try_for_each(|n| phrase_positions(n, total))
        }
        Node::Not { of } | Node::File { of } => phrase_positions(of, total),
        n => match crate::compile::phrase_units(n) {
            Some(units) if units > 1 => {
                if units > MAX_PHRASE_POSITIONS {
                    return Err(format!(
                        "a phrase or word holds at most {MAX_PHRASE_POSITIONS} words"
                    ));
                }
                *total += units;
                if *total > MAX_QUERY_PHRASE_POSITIONS {
                    return Err(format!(
                        "phrases and words hold at most {MAX_QUERY_PHRASE_POSITIONS} words in all"
                    ));
                }
                Ok(())
            }
            _ => Ok(()),
        },
    }
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Lex> {
        self.toks.get(self.pos).map(|t| &t.lex)
    }

    fn span(&self) -> (usize, usize) {
        self.toks
            .get(self.pos)
            .map_or((self.text.len(), self.text.len()), |t| (t.start, t.end))
    }

    fn or(&mut self) -> Result<Node, ParseError> {
        let mut of = vec![self.and()?];
        while self.peek() == Some(&Lex::Or) {
            self.pos += 1;
            of.push(self.and()?);
        }
        Ok(if of.len() == 1 {
            of.pop().expect("one")
        } else {
            Node::Or { of }
        })
    }

    fn and(&mut self) -> Result<Node, ParseError> {
        let mut of = vec![self.near()?];
        loop {
            match self.peek() {
                None | Some(Lex::Or | Lex::RParen) => break,
                Some(Lex::And) => {
                    self.pos += 1;
                    of.push(self.near()?);
                }
                Some(_) => of.push(self.near()?),
            }
        }
        Ok(if of.len() == 1 {
            of.pop().expect("one")
        } else {
            Node::And { of }
        })
    }

    fn near(&mut self) -> Result<Node, ParseError> {
        let (start, _) = self.span();
        let first = self.unary()?;
        let Some(&Lex::Near(slop)) = self.peek() else {
            return Ok(first);
        };
        let mut field = None;
        let mut words = Vec::new();
        let mut take = |n: Node, at: (usize, usize)| -> Result<(), ParseError> {
            let (f, w) = match n {
                Node::Word { field, word } => (field, vec![word]),
                Node::Phrase { field, text } => {
                    (field, text.split_whitespace().map(str::to_string).collect())
                }
                _ => return err("NEAR joins words or phrases", at.0, at.1),
            };
            if *field.get_or_insert(f) != f {
                return err("NEAR terms must be in the same field", at.0, at.1);
            }
            words.extend(w);
            Ok(())
        };
        take(first, (start, start))?;
        let mut operands = 1;
        while let Some(&Lex::Near(n)) = self.peek() {
            if n != slop {
                let (s, e) = self.span();
                return err("use one NEAR distance per chain", s, e);
            }
            self.pos += 1;
            let at = self.span();
            let next = self.unary()?;
            take(next, at)?;
            operands += 1;
        }
        let (s, e) = self.span();
        if words.len() > MAX_NEAR_WORDS {
            return err(
                format!("NEAR joins at most {MAX_NEAR_WORDS} words"),
                start,
                e.max(s),
            );
        }
        // Each word of a phrase inside NEAR is a clause of its own.
        self.leaves += words.len() - operands;
        if self.leaves > MAX_CLAUSES {
            return err(format!("more than {MAX_CLAUSES} clauses"), start, e.max(s));
        }
        Ok(Node::Near {
            field: field.unwrap_or(TextField::Any),
            words,
            slop,
        })
    }

    fn unary(&mut self) -> Result<Node, ParseError> {
        if self.peek() == Some(&Lex::Not) {
            self.pos += 1;
            let inner = self.unary()?;
            return Ok(match inner {
                Node::Not { of } => *of,
                other => Node::Not {
                    of: Box::new(other),
                },
            });
        }
        self.primary()
    }

    fn leaf(&mut self, start: usize, end: usize) -> Result<(), ParseError> {
        self.leaves += 1;
        if self.leaves > MAX_CLAUSES {
            return err(format!("more than {MAX_CLAUSES} clauses"), start, end);
        }
        Ok(())
    }

    fn primary(&mut self) -> Result<Node, ParseError> {
        let (start, end) = self.span();
        let Some(tok) = self.toks.get(self.pos).cloned() else {
            return err("query ends early", start, end);
        };
        self.pos += 1;
        match tok.lex {
            Lex::LParen => {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return err(format!("nested deeper than {MAX_DEPTH}"), start, end);
                }
                if self.peek() == Some(&Lex::RParen) {
                    return err("empty parentheses", start, end + 1);
                }
                let inner = self.or()?;
                if self.peek() != Some(&Lex::RParen) {
                    let (s, e) = self.span();
                    return err("missing ')'", s, e);
                }
                self.pos += 1;
                self.depth -= 1;
                Ok(inner)
            }
            Lex::RParen => err("unexpected ')'", start, end),
            Lex::Or | Lex::And | Lex::Near(_) => {
                err("operator without a term before it", start, end)
            }
            Lex::Not => unreachable!("handled by unary"),
            Lex::Quoted(text) => {
                self.leaf(start, end)?;
                phrase(TextField::Any, &text, start, end)
            }
            Lex::Word(w) => {
                self.leaf(start, end)?;
                word(TextField::Any, &w, start, end)
            }
            Lex::Regex(pattern) => {
                self.leaf(start, end)?;
                self.regexes += 1;
                if self.regexes > MAX_REGEX_CLAUSES {
                    return Err(ParseError {
                        reason: Some(REGEX_TOO_MANY),
                        message: format!(
                            "Use at most {MAX_REGEX_CLAUSES} /regex/ terms in one search."
                        ),
                        start,
                        end,
                    });
                }
                regex_node(pattern, start, end)
            }
            Lex::Field(name, value) => {
                self.leaf(start, end)?;
                let kind = field(&name).expect("lexer checked");
                let vstart = start + name.len() + 1;
                if value.is_empty() {
                    // name:"dark knight"
                    if let (FieldKind::Text(f), Some(Lex::Quoted(text))) =
                        (kind, self.peek().cloned())
                    {
                        let end = self.toks[self.pos].end;
                        self.pos += 1;
                        return phrase(f, &text, start, end);
                    }
                    // file:(ext:flac size:>50MB), file:"dark knight"
                    if kind == FieldKind::File
                        && matches!(self.peek(), Some(Lex::LParen | Lex::Quoted(_)))
                    {
                        let inner = self.primary()?;
                        let end = self.toks[self.pos - 1].end;
                        return file(inner, start, end);
                    }
                    if let FieldKind::Later(what) = kind {
                        return err(format!("{name}: arrives with {what}"), start, end);
                    }
                    return err(format!("{name}: needs a value"), start, end);
                }
                field_value(kind, &name, &value, vstart, end, self.units)
            }
        }
    }
}

fn phrase(field: TextField, text: &str, start: usize, end: usize) -> Result<Node, ParseError> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return err("empty phrase", start, end);
    }
    Ok(Node::Phrase { field, text })
}

fn word(field: TextField, w: &str, start: usize, end: usize) -> Result<Node, ParseError> {
    if field == TextField::Any
        && let Some(h) = bare_hash(w)
    {
        return Ok(Node::Hash { hash: h });
    }
    if let Some(rest) = w.strip_prefix('~') {
        if rest.chars().count() < 3 {
            return err("fuzzy terms need at least 3 letters", start, end);
        }
        let distance = if rest.chars().count() < 6 { 1 } else { 2 };
        return Ok(Node::Fuzzy {
            field,
            word: rest.to_string(),
            distance,
        });
    }
    if let Some(prefix) = w.strip_suffix('*') {
        if prefix.chars().count() < 2 || prefix.contains('*') {
            return err("prefixes need at least 2 letters", start, end);
        }
        return Ok(Node::Prefix {
            field,
            prefix: prefix.to_string(),
        });
    }
    if w.contains('*') {
        return err("'*' only works at the end of a word", start, end);
    }
    Ok(Node::Word {
        field,
        word: w.to_string(),
    })
}

/// A bare 40-hex info hash or a magnet link.
fn bare_hash(w: &str) -> Option<String> {
    if w.len() == 40 && w.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(w.to_ascii_lowercase());
    }
    let rest = w.strip_prefix("magnet:?")?;
    rest.split('&').find_map(|kv| {
        let h = kv.strip_prefix("xt=urn:btih:")?;
        (h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit())).then(|| h.to_ascii_lowercase())
    })
}

fn field_value(
    kind: FieldKind,
    name: &str,
    value: &str,
    start: usize,
    end: usize,
    units: Units,
) -> Result<Node, ParseError> {
    match kind {
        FieldKind::Text(f) => word(f, value, start, end),
        FieldKind::Num(f) => {
            let unit: fn(&str) -> Option<u64> = if f.is_count() {
                parse_count
            } else if units == Units::Typed && f.reads_typed_units() {
                parse_bytes_typed
            } else {
                parse_bytes
            };
            let (lo, hi) = range(value, unit, start, end)?;
            Ok(Node::Range { field: f, lo, hi })
        }
        FieldKind::Date(f) => {
            let (from, to) = date_range(value, start, end)?;
            Ok(Node::Date { field: f, from, to })
        }
        FieldKind::Ext => {
            let mut any = Vec::new();
            for e in value.split(',') {
                let e = e.trim_start_matches('.').to_ascii_lowercase();
                if e.is_empty() || e.len() > 10 || !e.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    return err(
                        format!("{name}: expects extensions like mkv,mp4"),
                        start,
                        end,
                    );
                }
                if !any.contains(&e) {
                    any.push(e);
                }
            }
            Ok(Node::Ext { any })
        }
        FieldKind::Flag(flag) => {
            let value = match value {
                "yes" | "true" | "1" => true,
                "no" | "false" | "0" => false,
                _ => return err(format!("{name}: expects yes or no"), start, end),
            };
            Ok(Node::Flag {
                name: flag.to_string(),
                value,
            })
        }
        FieldKind::Hash => match bare_hash(value) {
            Some(hash) => Ok(Node::Hash { hash }),
            None => err("hash: expects 40 hex digits", start, end),
        },
        FieldKind::Magnet => match bare_hash(&format!("magnet:{value}")) {
            Some(hash) => Ok(Node::Hash { hash }),
            None => err("magnet link without a btih hash", start, end),
        },
        FieldKind::Tag(key) => {
            let mut any = Vec::new();
            for v in value.split(',') {
                let v = tag_value(key, v).ok_or_else(|| ParseError {
                    reason: None,
                    message: tag_help(key, name, v),
                    start,
                    end,
                })?;
                if !any.contains(&v) {
                    any.push(v);
                }
            }
            Ok(Node::Tag { key, any })
        }
        FieldKind::Verified => {
            let any = any_of(value, Verified::from_name).ok_or_else(|| ParseError {
                reason: None,
                message: format!("{name}: expects yes, no or imported"),
                start,
                end,
            })?;
            Ok(Node::Verified { any })
        }
        FieldKind::Source => {
            let any = any_of(value, source_value).ok_or_else(|| ParseError {
                reason: None,
                message: format!(
                    "{name}: expects source ids like nyaa,dht (letters, digits, . _ -; \
                     at most {MAX_SOURCE_BYTES} bytes each)"
                ),
                start,
                end,
            })?;
            Ok(Node::Source { any })
        }
        FieldKind::Network => {
            let any = any_of(value, |v| Network::from_name(&v.to_ascii_lowercase())).ok_or_else(
                || ParseError {
                    reason: None,
                    message: format!(
                        "{name}: expects one of {}",
                        Network::ALL.map(Network::as_str).join(", ")
                    ),
                    start,
                    end,
                },
            )?;
            Ok(Node::Network { any })
        }
        FieldKind::Share(by) => share(by, name, value, start, end),
        FieldKind::File => file(word(TextField::Any, value, start, end)?, start, end),
        FieldKind::TimeOfDay => {
            let (from, to) = time_range(value).ok_or_else(|| ParseError {
                reason: None,
                message: format!("{name}: expects a time of day or range like 22:00..02:00"),
                start,
                end,
            })?;
            Ok(Node::TimeOfDay { from, to })
        }
        FieldKind::Sig => match sig_value(value) {
            Some(sig) => Ok(Node::Sig { sig }),
            None => err(
                format!(
                    "{name}: use all {SIG_DIGITS} hex digits of a payload signature, or paste \
                     an info hash (40 hex digits)"
                ),
                start,
                end,
            ),
        },
        FieldKind::Later(what) => err(format!("{name}: arrives with {what}"), start, end),
    }
}

/// Hex digits in a `sig:` payload signature: a whole `u64`.
pub const SIG_DIGITS: usize = 16;

/// A `sig:` value, lowercased: a payload signature, or an info hash (or
/// magnet link) whose payload to match.
fn sig_value(v: &str) -> Option<String> {
    if v.len() == SIG_DIGITS && v.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(v.to_ascii_lowercase());
    }
    bare_hash(v)
}

/// A payload signature's `sig:` form.
pub fn sig_hex(sig: u64) -> String {
    format!("{sig:0width$x}", width = SIG_DIGITS)
}

/// A comma-separated list of values, each read by `read`, without
/// repeats, in first-seen order; `None` when any can't be read.
fn any_of<T: PartialEq>(value: &str, read: impl Fn(&str) -> Option<T>) -> Option<Vec<T>> {
    let mut any = Vec::new();
    for v in value.split(',') {
        let v = read(v)?;
        if !any.contains(&v) {
            any.push(v);
        }
    }
    Some(any)
}

fn file(of: Node, start: usize, end: usize) -> Result<Node, ParseError> {
    if !crate::files::file_clause_ok(&of) {
        return err(
            "file:(…) takes words, phrases, name:, path:, ext: and size:",
            start,
            end,
        );
    }
    Ok(Node::File { of: Box::new(of) })
}

/// Longest keyword value accepted.
const MAX_TAG_BYTES: usize = 64;

/// A keyword value as the index holds it, or `None` if it can't be one.
pub(crate) fn tag_value(key: TagKey, v: &str) -> Option<String> {
    use lodestar_classify::{AdultKind, ContentType, ResolvedVia, Structure};
    let mut lower = v.to_lowercase();
    // `res:360` is read as `360p`, so both spellings land on the same
    // stored form (the parser files 360p under 480p), and the limit
    // applies to that form, which is what renders.
    let bare_res =
        key == TagKey::Res && !lower.is_empty() && lower.bytes().all(|b| b.is_ascii_digit());
    if bare_res {
        lower.push('p');
    }
    if lower.is_empty() || lower.len() > MAX_TAG_BYTES {
        return None;
    }
    let release_key = match key {
        TagKey::Type => return ContentType::from_name(&lower).map(|t| t.as_str().to_owned()),
        TagKey::Has => return Structure::from_name(&lower).map(|_| lower),
        TagKey::Resolved => {
            return ResolvedVia::from_name(&lower).map(|r| r.as_str().to_owned());
        }
        TagKey::Adult => return AdultKind::from_name(&lower).map(|k| k.as_str().to_owned()),
        TagKey::Group => return Some(lower),
        TagKey::Res => "res",
        TagKey::Hdr => "hdr",
        TagKey::Codec => "vcodec",
        TagKey::Audio => "acodec",
        TagKey::Lang => "lang",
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
        | TagKey::Wikidata => return id_value(key, v),
    };
    // Read the value the way the parser reads it in a name, so aliases
    // (`x265`, `4k`, `dovi`, `french`) land on the stored form.
    let v = if bare_res { lower.as_str() } else { v };
    let parsed = lodestar_release_parser::parse(&format!("A [{v}]"));
    if let Some((_, found)) = parsed.fields().into_iter().find(|(k, _)| *k == release_key) {
        return found.split(", ").next().map(str::to_owned);
    }
    // Otherwise take it as written, if it looks like a stored value
    // (`fr`, `1080p`).
    let plain = lower
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if !plain {
        return None;
    }
    Some(lower)
}

fn tag_help(key: TagKey, name: &str, v: &str) -> String {
    use lodestar_classify::{AdultKind, ContentType, ResolvedVia, Structure};
    let list = |names: Vec<&str>| names.join(", ");
    match key {
        TagKey::Type => format!(
            "{name}: expects one of {}",
            list(ContentType::ALL.iter().map(|t| t.as_str()).collect())
        ),
        TagKey::Has => format!(
            "{name}: expects one of {}",
            list(Structure::NAMED.iter().map(|(_, n)| *n).collect())
        ),
        TagKey::Resolved => format!(
            "{name}: expects one of {}",
            list(ResolvedVia::ALL.iter().map(|r| r.as_str()).collect())
        ),
        TagKey::Adult => format!(
            "{name}: expects one of {}",
            list(AdultKind::ALL.iter().map(|k| k.as_str()).collect())
        ),
        TagKey::Imdb => format!("{name}: expects an IMDb title id like tt0111161"),
        TagKey::Mbid => format!("{name}: expects a MusicBrainz id (a UUID)"),
        TagKey::Olid => format!("{name}: expects an Open Library id like OL123M or OL45W"),
        TagKey::Discogs => format!("{name}: expects a Discogs id like r123 or m45"),
        TagKey::Wikidata => format!("{name}: expects a Wikidata item like Q42"),
        k if k.is_id() => format!("{name}: expects a number"),
        _ => format!("{name}: can't read {v:?}"),
    }
}

/// An external id as the index holds it (ENR-11), or `None` if it can't
/// be one: the scheme's stored form ([`lodestar_store::claims::id_ok`]),
/// lower-cased. Lenient where the spelling is unambiguous: an IMDb id
/// may drop its `tt` or its zero padding (`111161` is `tt0111161`), a
/// number may carry leading zeros, and case doesn't matter. Numbers stay
/// strings: they may be past `u64` (ENR-9).
pub fn id_value(key: TagKey, v: &str) -> Option<String> {
    use lodestar_store::claims::id_ok;
    if v.is_empty() || v.len() > MAX_TAG_BYTES || !v.is_ascii() {
        return None;
    }
    let digits = |d: &str| -> Option<String> {
        if d.is_empty() || !d.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let d = d.trim_start_matches('0');
        (!d.is_empty()).then(|| d.to_owned())
    };
    let scheme = key.as_str();
    let stored = match key {
        TagKey::Imdb => {
            let lower = v.to_ascii_lowercase();
            let d = digits(lower.strip_prefix("tt").unwrap_or(&lower))?;
            format!("tt{d:0>7}")
        }
        TagKey::Tmdb
        | TagKey::Tvdb
        | TagKey::Anidb
        | TagKey::Anilist
        | TagKey::Igdb
        | TagKey::Steam => digits(v)?,
        TagKey::Mbid => v.to_ascii_lowercase(),
        TagKey::Olid => v.to_ascii_uppercase(),
        TagKey::Discogs => v.to_ascii_lowercase(),
        TagKey::Wikidata => v.to_ascii_uppercase(),
        _ => return None,
    };
    id_ok(scheme, &stored).then(|| stored.to_ascii_lowercase())
}

/// `cat:video` (any), `cat:video>=80%`, `cat:software=0`,
/// `bytes:video=10..50`.
fn share(
    by: ShareBy,
    name: &str,
    value: &str,
    start: usize,
    end: usize,
) -> Result<Node, ParseError> {
    use lodestar_classify::Category;
    let split = value.find(['<', '>', '=']).unwrap_or(value.len());
    let (cat, rest) = value.split_at(split);
    let cat = cat.to_ascii_lowercase();
    let Some(cat) = Category::ALL.iter().find(|c| c.as_str() == cat) else {
        let names: Vec<&str> = Category::ALL.iter().map(|c| c.as_str()).collect();
        return err(
            format!("{name}: expects a category: {}", names.join(", ")),
            start,
            end,
        );
    };
    let (lo, hi) = if rest.is_empty() {
        (1, 100)
    } else {
        let rest = rest
            .strip_prefix('=')
            .filter(|r| r.contains(".."))
            .unwrap_or(rest);
        let (lo, hi) = range(rest, parse_percent, start, end)?;
        let (lo, hi) = (lo.unwrap_or(0), hi.unwrap_or(100).min(100));
        if lo > hi {
            return err(format!("{name}: shares run 0–100%"), start, end);
        }
        (lo as u8, hi as u8)
    };
    Ok(Node::Share {
        by,
        cat: cat.as_str().to_owned(),
        lo,
        hi,
    })
}

fn parse_percent(s: &str) -> Option<u64> {
    s.strip_suffix('%').unwrap_or(s).parse().ok()
}

// ---- values ----------------------------------------------------------------

/// `>x`, `>=x`, `<x`, `<=x`, `=x`, `x`, `a..b`, `a..`, `..b`, inclusive;
/// `a..<b` stops short of `b`.
fn range(
    value: &str,
    unit: fn(&str) -> Option<u64>,
    start: usize,
    end: usize,
) -> Result<(Option<u64>, Option<u64>), ParseError> {
    let bad = || ParseError {
        reason: None,
        message: format!("can't read {value:?} as a number or range"),
        start,
        end,
    };
    let one = |s: &str| unit(s).ok_or_else(bad);
    if let Some((a, b)) = value.split_once("..") {
        let lo = if a.is_empty() { None } else { Some(one(a)?) };
        // `a..<b` excludes `b`, as `<b` does.
        let hi = match b.strip_prefix('<') {
            Some(b) => Some(one(b)?.checked_sub(1).ok_or_else(bad)?),
            None if b.is_empty() => None,
            None => Some(one(b)?),
        };
        if lo.is_none() && hi.is_none() {
            return Err(bad());
        }
        if let (Some(l), Some(h)) = (lo, hi)
            && l > h
        {
            return err("range runs backwards", start, end);
        }
        return Ok((lo, hi));
    }
    Ok(if let Some(v) = value.strip_prefix(">=") {
        (Some(one(v)?), None)
    } else if let Some(v) = value.strip_prefix("<=") {
        (None, Some(one(v)?))
    } else if let Some(v) = value.strip_prefix('>') {
        (Some(one(v)?.saturating_add(1)), None)
    } else if let Some(v) = value.strip_prefix('<') {
        (None, Some(one(v)?.checked_sub(1).ok_or_else(bad)?))
    } else {
        let v = one(value.strip_prefix('=').unwrap_or(value))?;
        (Some(v), Some(v))
    })
}

fn parse_count(s: &str) -> Option<u64> {
    s.parse().ok()
}

/// `4GB`, `700MB`, `1.5GiB`, `512`, as stored text reads them
/// ([`Units::Stored`]): KB/MB/GB/TB are binary (1024-based).
fn parse_bytes(s: &str) -> Option<u64> {
    let lower = s.to_ascii_lowercase();
    let split = lower
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(lower.len());
    let (num, unit) = lower.split_at(split);
    let mult: u64 = match unit {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1 << 40,
        _ => return None,
    };
    scaled(num, mult)
}

/// A size as the user types it now ([`Units::Typed`]): `KB`/`MB`/`GB`/
/// `TB` count in 1,000s; every other form reads as [`parse_bytes`] does.
fn parse_bytes_typed(s: &str) -> Option<u64> {
    let lower = s.to_ascii_lowercase();
    let split = lower
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(lower.len());
    let (num, unit) = lower.split_at(split);
    let mult: u64 = match unit {
        "kb" => 1_000,
        "mb" => 1_000_000,
        "gb" => 1_000_000_000,
        "tb" => 1_000_000_000_000,
        _ => return parse_bytes(s),
    };
    scaled(num, mult)
}

/// `num` (digits with at most one `.`; up to 9 fraction digits count)
/// times `mult`, or `None` past `u64`.
pub(crate) fn scaled(num: &str, mult: u64) -> Option<u64> {
    if num.is_empty() || num.matches('.').count() > 1 || num.len() > 20 {
        return None;
    }
    let (int, frac) = num.split_once('.').unwrap_or((num, ""));
    let int: u64 = if int.is_empty() { 0 } else { int.parse().ok()? };
    let mut value = int.checked_mul(mult)?;
    if !frac.is_empty() {
        let digits = frac.len().min(9) as u32;
        let f: u64 = frac[..digits as usize].parse().ok()?;
        let scale = 10u64.pow(digits);
        // A decimal unit divides exactly, without the overflow of
        // `f * mult` (`1.123456789TB`). A binary one never does, so stored
        // text reads as it always has.
        let part = if mult.is_multiple_of(scale) {
            f.checked_mul(mult / scale)?
        } else {
            f.checked_mul(mult)? / scale
        };
        value = value.checked_add(part)?;
    }
    Some(value)
}

/// `<7d` (newer than 7 days ago), `>2w` (older), `2026-01-01` (that UTC
/// day), `2026-01-01..2026-03-31`, `>2026-01-01`, open ranges.
fn date_range(
    value: &str,
    start: usize,
    end: usize,
) -> Result<(Option<When>, Option<When>), ParseError> {
    let bad = || ParseError {
        reason: None,
        message: format!("can't read {value:?} as a date, range or age like <7d"),
        start,
        end,
    };
    if let Some(v) = value.strip_prefix('<') {
        return Ok((Some(When::Ago(duration(v).ok_or_else(bad)?)), None));
    }
    if let Some(v) = value.strip_prefix('>') {
        if let Some(d) = duration(v) {
            return Ok((None, Some(When::Ago(d))));
        }
        let day = day_start(v).ok_or_else(bad)?;
        return Ok((Some(When::At(day + 86_400)), None));
    }
    if let Some((a, b)) = value.split_once("..") {
        let from = if a.is_empty() {
            None
        } else {
            Some(When::At(day_start(a).ok_or_else(bad)?))
        };
        let to = if b.is_empty() {
            None
        } else {
            Some(When::At(day_start(b).ok_or_else(bad)? + 86_399))
        };
        if from.is_none() && to.is_none() {
            return Err(bad());
        }
        if let (Some(When::At(f)), Some(When::At(t))) = (from, to)
            && f > t
        {
            return err("range runs backwards", start, end);
        }
        return Ok((from, to));
    }
    let day = day_start(value).ok_or_else(bad)?;
    Ok((Some(When::At(day)), Some(When::At(day + 86_399))))
}

/// `22:00..02:00` (wrapping past midnight), `9..17` (whole hours: 09:00
/// to 17:59), `22:30` (that minute), in minutes after midnight.
fn time_range(value: &str) -> Option<(u16, u16)> {
    let digits = |s: &str| !s.is_empty() && s.len() <= 2 && s.bytes().all(|b| b.is_ascii_digit());
    let point = |s: &str, last: bool| -> Option<u16> {
        let (h, m) = match s.split_once(':') {
            Some((h, m)) => (h, Some(m)),
            None => (s, None),
        };
        if !digits(h) {
            return None;
        }
        let h: u16 = h.parse().ok().filter(|h| *h < 24)?;
        let m: u16 = match m {
            Some(m) if m.len() == 2 && digits(m) => m.parse().ok().filter(|m| *m < 60)?,
            Some(_) => return None,
            None if last => 59,
            None => 0,
        };
        Some(h * 60 + m)
    };
    match value.split_once("..") {
        Some((a, b)) => Some((point(a, false)?, point(b, true)?)),
        None => Some((point(value, false)?, point(value, true)?)),
    }
}

/// `30m`, `6h`, `7d`, `2w`, `3mo`, `1y` in seconds.
fn duration(s: &str) -> Option<i64> {
    let split = s.find(|c: char| !c.is_ascii_digit())?;
    let (n, unit) = s.split_at(split);
    let n: i64 = n.parse().ok().filter(|n| *n > 0)?;
    let secs = match unit {
        "m" | "min" => 60,
        "h" => 3600,
        "d" => 86_400,
        "w" => 7 * 86_400,
        "mo" => 30 * 86_400,
        "y" => 365 * 86_400,
        _ => return None,
    };
    n.checked_mul(secs).filter(|s| *s <= 200 * 365 * 86_400)
}

/// Unix time of 00:00 UTC on `YYYY-MM-DD`.
fn day_start(s: &str) -> Option<i64> {
    let mut it = s.split('-');
    let (y, m, d) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some() || y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return None;
    }
    let (y, m, d): (i64, u32, u32) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days_in = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1970..=2200).contains(&y)
        || !(1..=12).contains(&m)
        || d == 0
        || d > days_in[m as usize - 1]
    {
        return None;
    }
    // Days from civil (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400)
}

fn date_text(t: i64) -> String {
    // Civil from days.
    let z = t.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

// ---- rendering -------------------------------------------------------------

impl Node {
    /// Whether any clause tests this flag.
    pub fn mentions_flag(&self, flag: &str) -> bool {
        match self {
            Node::Flag { name, .. } => name == flag,
            Node::And { of } | Node::Or { of } => of.iter().any(|n| n.mentions_flag(flag)),
            Node::Not { of } | Node::File { of } => of.mentions_flag(flag),
            _ => false,
        }
    }

    /// Whether the query tests the `key` facet anywhere.
    pub fn mentions_tag(&self, key: TagKey) -> bool {
        match self {
            Node::Tag { key: k, .. } => *k == key,
            Node::And { of } | Node::Or { of } => of.iter().any(|n| n.mentions_tag(key)),
            Node::Not { of } | Node::File { of } => of.mentions_tag(key),
            _ => false,
        }
    }

    /// Whether any clause tests `verified:`, `source:` or `network:`,
    /// `sig:`, a `/…/` regex (RX-1) or an external id (`imdb:` and the
    /// rest, ENR-11, read from claims at indexing): what only the search
    /// index knows or runs, so a filter rule can't test it (the judge
    /// would call it no match, and negated, a match for everything).
    pub fn mentions_provenance(&self) -> bool {
        match self {
            Node::Verified { .. }
            | Node::Source { .. }
            | Node::Network { .. }
            | Node::Sig { .. }
            | Node::Regex { .. } => true,
            Node::Tag { key, .. } => key.is_id(),
            Node::And { of } | Node::Or { of } => of.iter().any(Node::mentions_provenance),
            Node::Not { of } | Node::File { of } => of.mentions_provenance(),
            _ => false,
        }
    }

    /// Whether any clause is `sig:<info hash>`, which resolves a reference
    /// torrent ([`Node::with_default_visibility`]).
    pub fn mentions_same_payload(&self) -> bool {
        match self {
            Node::Sig { sig } => sig.len() != SIG_DIGITS,
            Node::And { of } | Node::Or { of } => of.iter().any(Node::mentions_same_payload),
            Node::Not { of } | Node::File { of } => of.mentions_same_payload(),
            _ => false,
        }
    }

    /// The query with a search's default visibility: filter-hidden,
    /// unverified and Adult torrents left out, as `/search` leaves them
    /// out with Adult hidden. For a caller with no request visibility (a
    /// saved search's alerts), so a `sig:<info hash>` reference a request
    /// couldn't see resolves like an unknown hash (GS-0).
    pub fn with_default_visibility(self) -> Node {
        let no_adult = Node::Not {
            of: Box::new(Node::Tag {
                key: TagKey::Type,
                any: vec!["adult".into()],
            }),
        };
        match self.without_hidden().without_unverified() {
            Node::And { mut of } => {
                of.push(no_adult);
                Node::And { of }
            }
            other => Node::And {
                of: vec![other, no_adult],
            },
        }
    }

    /// Whether any clause tests `verified:`.
    pub fn mentions_verified(&self) -> bool {
        match self {
            Node::Verified { .. } => true,
            Node::And { of } | Node::Or { of } => of.iter().any(Node::mentions_verified),
            Node::Not { of } => of.mentions_verified(),
            _ => false,
        }
    }

    /// The query with unverified items left out (§18.6: hidden unless
    /// asked for), unless it names `verified:` itself: `verified:yes,imported`
    /// ([`Verified::SHOWN`]), so imported torrents stay visible (§18.5). A
    /// search applies it to the user's query, as [`Node::without_hidden`].
    pub fn without_unverified(self) -> Node {
        if self.mentions_verified() {
            return self;
        }
        let verified = Node::Verified {
            any: Verified::SHOWN.to_vec(),
        };
        match self {
            Node::All => verified,
            Node::And { mut of } => {
                of.push(verified);
                Node::And { of }
            }
            other => Node::And {
                of: vec![other, verified],
            },
        }
    }

    /// The tracked fields ([`crate::population`]) whose clauses in this
    /// query match only the documents that carry them, in first-seen
    /// order: while one is being backfilled, some matches are missing,
    /// and the search says so. `network:` isn't among them, nor is a
    /// `verified:` clause that takes `yes` and `imported` together or
    /// neither: they're complete on a partly backfilled index by
    /// construction (see `compile.rs`). One that takes only one of the
    /// two is: a document written before `imported` existed says `yes`
    /// until the walk rewrites it (X-import-verified-no).
    pub fn population_fields(&self) -> Vec<&'static str> {
        fn walk(n: &Node, out: &mut Vec<&'static str>) {
            match n {
                Node::Verified { any }
                    if any.contains(&Verified::Yes) != any.contains(&Verified::Imported) =>
                {
                    if !out.contains(&"verified") {
                        out.push("verified");
                    }
                }
                Node::Source { .. } => {
                    if !out.contains(&"source") {
                        out.push("source");
                    }
                }
                Node::Sig { sig } => {
                    if !out.contains(&"payload_sig") {
                        out.push("payload_sig");
                    }
                    // A signature (not `sig:<info hash>`, which reads the
                    // reference's `payload_sig` only) matches either
                    // variant.
                    if sig.len() == SIG_DIGITS && !out.contains(&"payload_sig_flags") {
                        out.push("payload_sig_flags");
                    }
                }
                Node::And { of } | Node::Or { of } => of.iter().for_each(|n| walk(n, out)),
                Node::Not { of } => walk(of, out),
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(self, &mut out);
        out
    }

    /// The query with torrents a filter rule hid left out (§20.3), unless
    /// it asks about hidden torrents itself.
    pub fn without_hidden(self) -> Node {
        if self.mentions_flag("hidden") {
            return self;
        }
        let visible = Node::Flag {
            name: "hidden".into(),
            value: false,
        };
        match self {
            Node::All => visible,
            Node::And { mut of } => {
                of.push(visible);
                Node::And { of }
            }
            other => Node::And {
                of: vec![other, visible],
            },
        }
    }

    /// Whether the query has a `time:` clause, whose matches depend on
    /// the user's zone.
    pub fn has_time_of_day(&self) -> bool {
        crate::compile::has_time_of_day(self)
    }

    /// Whether the query has a `file:(…)` clause, so its results have
    /// matched files ([`SearchIndex::matched_files`]).
    ///
    /// [`SearchIndex::matched_files`]: crate::SearchIndex::matched_files
    pub fn has_file_clause(&self) -> bool {
        match self {
            Node::And { of } | Node::Or { of } => of.iter().any(Node::has_file_clause),
            Node::Not { of } => of.has_file_clause(),
            Node::File { .. } => true,
            _ => false,
        }
    }

    /// Whether the query has a `/…/` clause anywhere. Its result isn't
    /// cached: a time-budget stop makes it partial
    /// ([`crate::regex_verify::stopped`]), and its lease holds each
    /// clause's verified matches.
    ///
    /// It looks inside `file:(…)` too, although the parser refuses a
    /// regex there (`files::file_clause_ok`): a stored node isn't
    /// trusted to have come from the parser.
    pub fn has_regex(&self) -> bool {
        self.regex_clauses() > 0
    }

    /// The `/…/` clauses in the query, `file:(…)` included (see
    /// [`Node::has_regex`]); at most [`MAX_REGEX_CLAUSES`] from the
    /// parser.
    pub fn regex_clauses(&self) -> usize {
        match self {
            Node::And { of } | Node::Or { of } => of.iter().map(Node::regex_clauses).sum(),
            Node::Not { of } | Node::File { of } => of.regex_clauses(),
            Node::Regex { .. } => 1,
            _ => 0,
        }
    }

    /// Canonical query text; [`parse`] of it gives back the same AST
    /// under either reading ([`Units`]). Sizes are bytes or IEC units
    /// only, so this is the text anything stored holds: every release
    /// reads it the same way.
    pub fn to_query(&self) -> String {
        let mut s = String::new();
        self.render(&mut s, false, Units::Stored);
        s
    }

    /// The query as the user would type it now: [`to_query`](Self::to_query),
    /// except that a `size:` or `largest:` bound that's a round decimal
    /// size echoes in `KB`/`MB`/`GB`/`TB` (`size:>10GB`, §10.12).
    /// [`parse_with`] and [`Units::Typed`] give back the same AST.
    ///
    /// Never persist this: only the query bar, the URL, `/parse`'s and
    /// natural phrasing's `canonical` and display read it. Stored text
    /// read with [`Units::Stored`] would mean 7% more per GB.
    ///
    /// It can be a byte longer than [`to_query`](Self::to_query) per bound
    /// (`0..<1KiB` for `0..1023`); past [`MAX_QUERY_BYTES`] it falls back to that
    /// text, which reads back the same, so an echo that fits as stored
    /// text never fails to parse again.
    pub fn to_query_typed(&self) -> String {
        let mut s = String::new();
        self.render(&mut s, false, Units::Typed);
        if s.len() > MAX_QUERY_BYTES {
            return self.to_query();
        }
        s
    }

    fn render(&self, out: &mut String, nested: bool, units: Units) {
        let text_field = |f: TextField| match f {
            TextField::Any => "",
            TextField::Name => "name:",
            TextField::Path => "path:",
            TextField::Title => "title:",
        };
        match self {
            Node::All => {}
            Node::And { of } => {
                if nested {
                    out.push('(');
                }
                for (i, n) in of.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    n.render(out, matches!(n, Node::Or { .. } | Node::And { .. }), units);
                }
                if nested {
                    out.push(')');
                }
            }
            Node::Or { of } => {
                if nested {
                    out.push('(');
                }
                for (i, n) in of.iter().enumerate() {
                    if i > 0 {
                        out.push_str(" | ");
                    }
                    n.render(out, matches!(n, Node::Or { .. }), units);
                }
                if nested {
                    out.push(')');
                }
            }
            Node::Not { of } => {
                out.push('-');
                of.render(
                    out,
                    matches!(**of, Node::And { .. } | Node::Or { .. } | Node::Near { .. }),
                    units,
                );
            }
            Node::Word { field, word } => {
                let _ = write!(out, "{}{word}", text_field(*field));
            }
            // `/` and `"` escaped again, as the lexer reads them. Every
            // pattern the parser yields renders back to itself. A node it
            // didn't make may not: one ending in an unpaired `\` (it would
            // escape the closing `/`; compile refuses it), or one that
            // can't start or end where a word could (`Regex(" x")` renders
            // `/ x/`, which reads back as words; `Regex(")x")` renders text
            // that doesn't parse).
            Node::Regex { pattern } => {
                out.push('/');
                let mut escaped = false;
                for c in pattern.chars() {
                    if matches!(c, '/' | '"') && !escaped {
                        out.push('\\');
                    }
                    escaped = c == '\\' && !escaped;
                    out.push(c);
                }
                out.push('/');
            }
            Node::Phrase { field, text } => {
                let _ = write!(out, "{}\"{text}\"", text_field(*field));
            }
            Node::Near { field, words, slop } => {
                // Negated, it needs brackets: `-a NEAR b` reads as NEAR
                // applied to `-a`.
                if nested {
                    out.push('(');
                }
                for (i, w) in words.iter().enumerate() {
                    if i > 0 {
                        let _ = write!(out, " NEAR/{slop} ");
                    }
                    // Words from a phrase can look like operators or
                    // syntax; quoting keeps them words.
                    if is_plain_word(w) {
                        let _ = write!(out, "{}{w}", text_field(*field));
                    } else {
                        let _ = write!(out, "{}\"{w}\"", text_field(*field));
                    }
                }
                if nested {
                    out.push(')');
                }
            }
            Node::Prefix { field, prefix } => {
                let _ = write!(out, "{}{prefix}*", text_field(*field));
            }
            Node::Fuzzy { field, word, .. } => {
                let _ = write!(out, "{}~{word}", text_field(*field));
            }
            Node::Range { field, lo, hi } => {
                let name = match field {
                    NumField::Size => "size",
                    NumField::Files => "files",
                    NumField::Largest => "largest",
                    NumField::Piece => "piece",
                    NumField::Year => "year",
                    NumField::Season => "s",
                    NumField::Episode => "e",
                    NumField::Junk => "junk",
                    NumField::Seeders => "seeders",
                    NumField::Leechers => "leechers",
                    NumField::Trackers => "trackers",
                    NumField::Dht => "dht",
                };
                let count = field.is_count();
                let typed = units == Units::Typed && field.reads_typed_units();
                let v = |n: u64| match (count, typed) {
                    (true, _) => n.to_string(),
                    (false, false) => bytes_text(n),
                    (false, true) => typed_bytes_text(n),
                };
                let round = |m: u64| in_unit(m) || (typed && in_decimal_unit(m));
                // A one-sided byte bound one short of (or past) a whole unit
                // reads as the exclusive form: `<16GiB`, `>4GiB`. A two-sided
                // range doesn't print `a..<b` in stored text: filter rules
                // store it, and a binary one release back can't parse it
                // (FX-6-I9). Typed text is never stored, so it may.
                let below = |n: u64| n.checked_add(1).filter(|&m| !count && round(m));
                let above = |n: u64| n.checked_sub(1).filter(|&m| !count && round(m));
                let _ = match (lo, hi) {
                    (Some(l), Some(h)) if l == h => write!(out, "{name}:{}", v(*l)),
                    (Some(l), Some(h)) => match below(*h).filter(|_| typed) {
                        Some(b) => write!(out, "{name}:{}..<{}", v(*l), v(b)),
                        None => write!(out, "{name}:{}..{}", v(*l), v(*h)),
                    },
                    (Some(l), None) => match above(*l) {
                        Some(a) => write!(out, "{name}:>{}", v(a)),
                        None => write!(out, "{name}:>={}", v(*l)),
                    },
                    (None, Some(h)) => match below(*h) {
                        Some(b) => write!(out, "{name}:<{}", v(b)),
                        None => write!(out, "{name}:<={}", v(*h)),
                    },
                    (None, None) => write!(out, "{name}:0.."),
                };
            }
            Node::Date { field, from, to } => {
                let name = field.name();
                let day = |t: &i64| date_text(*t);
                let _ = match (from, to) {
                    (Some(When::Ago(s)), None) => write!(out, "{name}:<{}", ago_text(*s)),
                    (None, Some(When::Ago(s))) => write!(out, "{name}:>{}", ago_text(*s)),
                    (Some(When::At(f)), Some(When::At(t)))
                        if t - f == 86_399 && f % 86_400 == 0 =>
                    {
                        write!(out, "{name}:{}", day(f))
                    }
                    (Some(When::At(f)), None) if f % 86_400 == 0 => {
                        write!(out, "{name}:>{}", day(&(f - 86_400)))
                    }
                    (f, t) => {
                        let end = |w: &Option<When>, last: bool| match w {
                            Some(When::At(t)) => day(&(if last { t - 86_399 } else { *t })),
                            _ => String::new(),
                        };
                        write!(out, "{name}:{}..{}", end(f, false), end(t, true))
                    }
                };
            }
            Node::Ext { any } => {
                let _ = write!(out, "ext:{}", any.join(","));
            }
            Node::Flag { name, value } => {
                let key = FIELDS
                    .iter()
                    .find(|(_, k)| matches!(k, FieldKind::Flag(f) if f == name))
                    .map_or(name.as_str(), |(n, _)| n);
                let _ = write!(out, "{key}:{}", if *value { "yes" } else { "no" });
            }
            Node::Hash { hash } => {
                let _ = write!(out, "hash:{hash}");
            }
            Node::Sig { sig } => {
                let _ = write!(out, "sig:{sig}");
            }
            Node::Tag { key, any } => {
                let _ = write!(out, "{}:{}", key.as_str(), any.join(","));
            }
            Node::Verified { any } => {
                let any: Vec<&str> = any.iter().map(|v| v.as_str()).collect();
                let _ = write!(out, "verified:{}", any.join(","));
            }
            Node::Source { any } => {
                let _ = write!(out, "source:{}", any.join(","));
            }
            Node::Network { any } => {
                let any: Vec<&str> = any.iter().map(|n| n.as_str()).collect();
                let _ = write!(out, "network:{}", any.join(","));
            }
            // Brackets that don't match, which the parser refuses: never
            // read back.
            Node::IdAtMost { max } => {
                let _ = write!(out, ")id<={max}(");
            }
            Node::File { of } => match **of {
                // A single word keeps the `file:word` form: in brackets,
                // `file:res:x`'s word would read as a field, and
                // `file:-x`'s as a negation.
                Node::Word {
                    field: TextField::Any,
                    ..
                }
                | Node::Prefix {
                    field: TextField::Any,
                    ..
                }
                | Node::Fuzzy {
                    field: TextField::Any,
                    ..
                } => {
                    out.push_str("file:");
                    of.render(out, false, units);
                }
                _ => {
                    out.push_str("file:(");
                    of.render(out, false, units);
                    out.push(')');
                }
            },
            Node::Share { by, cat, lo, hi } => {
                let name = match by {
                    ShareBy::Count => "cat",
                    ShareBy::Bytes => "bytes",
                };
                let _ = match (lo, hi) {
                    (1, 100) => write!(out, "{name}:{cat}"),
                    (l, h) if l == h => write!(out, "{name}:{cat}={l}"),
                    (l, 100) => write!(out, "{name}:{cat}>={l}"),
                    (0, h) => write!(out, "{name}:{cat}<={h}"),
                    (l, h) => write!(out, "{name}:{cat}={l}..{h}"),
                };
            }
            Node::TimeOfDay { from, to } => {
                let _ = write!(
                    out,
                    "time:{:02}:{:02}..{:02}:{:02}",
                    from / 60,
                    from % 60,
                    to / 60,
                    to % 60
                );
            }
        }
    }
}

/// Whether `w` on its own parses back to the plain word `w`.
pub(crate) fn is_plain_word(w: &str) -> bool {
    matches!(
        parse(w),
        Ok(Node::Word { field: TextField::Any, word }) if word == w
    )
}

/// Whether `m` is a whole, nonzero number of KiB.
fn in_unit(m: u64) -> bool {
    m >= 1 << 10 && m.is_multiple_of(1 << 10)
}

/// Bytes in the largest IEC unit that divides them exactly (§10.12), else
/// plain bytes; `parse_bytes` reads every form back.
fn bytes_text(n: u64) -> String {
    for (unit, shift) in [("TiB", 40), ("GiB", 30), ("MiB", 20), ("KiB", 10)] {
        if n >= 1 << shift && n.is_multiple_of(1 << shift) {
            return format!("{}{unit}", n >> shift);
        }
    }
    n.to_string()
}

/// Whether `m` is a whole, nonzero number of KB (1,000 bytes).
fn in_decimal_unit(m: u64) -> bool {
    m >= 1_000 && m.is_multiple_of(1_000)
}

/// Significant digits of `n` written in base 10, trailing zeros dropped.
fn significant(mut n: u64) -> u32 {
    if n == 0 {
        return 1;
    }
    while n.is_multiple_of(10) {
        n /= 10;
    }
    n.ilog10() + 1
}

/// Bytes as the user would type them ([`Units::Typed`]): in the largest
/// decimal unit (`10GB`, `1.5GB`, `700MB`) when that takes fewer
/// significant digits than [`bytes_text`]'s IEC form, else that form. So
/// `10737418240` prints `10GiB` and `10000000000` prints `10GB`; a size
/// that's both (`4096000`) prints IEC. `parse_bytes_typed` reads every
/// form back.
fn typed_bytes_text(n: u64) -> String {
    let iec = bytes_text(n);
    if !in_decimal_unit(n) {
        return iec;
    }
    // `bytes_text` wrote a count and an IEC unit, or plain bytes.
    let count: u64 = iec
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .parse()
        .unwrap_or(n);
    if count != n && significant(count) <= significant(n) {
        return iec;
    }
    let (unit, mult) = [
        ("TB", 1_000_000_000_000u64),
        ("GB", 1_000_000_000),
        ("MB", 1_000_000),
        ("KB", 1_000),
    ]
    .into_iter()
    .find(|&(_, m)| n >= m)
    .expect("n is at least 1,000");
    let (int, frac) = (n / mult, n % mult);
    if frac == 0 {
        return format!("{int}{unit}");
    }
    // `n` is whole KB, so the fraction has at most 9 digits, all of
    // which `parse_bytes_typed` reads.
    let width = mult.ilog10() as usize;
    let digits = format!("{frac:0width$}");
    format!("{int}.{}{unit}", digits.trim_end_matches('0'))
}

fn ago_text(s: i64) -> String {
    for (unit, secs) in [("y", 365 * 86_400), ("d", 86_400), ("h", 3600), ("m", 60)] {
        if s % secs == 0 {
            return format!("{}{unit}", s / secs);
        }
    }
    format!("{}m", s / 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(word: &str) -> Node {
        Node::Word {
            field: TextField::Any,
            word: word.into(),
        }
    }

    #[test]
    fn words_phrases_and_operators() {
        assert_eq!(parse("").unwrap(), Node::All);
        assert_eq!(
            parse("dark knight").unwrap(),
            Node::And {
                of: vec![w("dark"), w("knight")]
            }
        );
        assert_eq!(
            parse("batman | joker OR bane").unwrap(),
            Node::Or {
                of: vec![w("batman"), w("joker"), w("bane")]
            }
        );
        assert_eq!(
            parse("(a | b) AND c -cam !ts").unwrap(),
            Node::And {
                of: vec![
                    Node::Or {
                        of: vec![w("a"), w("b")]
                    },
                    w("c"),
                    Node::Not {
                        of: Box::new(w("cam"))
                    },
                    Node::Not {
                        of: Box::new(w("ts"))
                    },
                ]
            }
        );
        assert_eq!(
            parse("name:\"dark  knight\"").unwrap(),
            Node::Phrase {
                field: TextField::Name,
                text: "dark knight".into()
            }
        );
        assert_eq!(
            parse("dark NEAR/3 knight").unwrap(),
            Node::Near {
                field: TextField::Any,
                words: vec!["dark".into(), "knight".into()],
                slop: 3
            }
        );
        assert_eq!(
            parse("comput*").unwrap(),
            Node::Prefix {
                field: TextField::Any,
                prefix: "comput".into()
            }
        );
        assert_eq!(
            parse("~knigth").unwrap(),
            Node::Fuzzy {
                field: TextField::Any,
                word: "knigth".into(),
                distance: 2
            }
        );
        // A hyphen inside a word isn't negation; Re:Zero isn't a field.
        assert_eq!(parse("web-dl").unwrap(), w("web-dl"));
        assert_eq!(parse("Re:Zero").unwrap(), w("Re:Zero"));
    }

    #[test]
    fn fields_and_values() {
        let gib = 1u64 << 30;
        assert_eq!(
            parse("size:>4GB").unwrap(),
            Node::Range {
                field: NumField::Size,
                lo: Some(4 * gib + 1),
                hi: None
            }
        );
        assert_eq!(
            parse("size:700MB..1.5GB").unwrap(),
            Node::Range {
                field: NumField::Size,
                lo: Some(700 << 20),
                hi: Some(gib + gib / 2)
            }
        );
        assert_eq!(
            parse("files:>=10").unwrap(),
            Node::Range {
                field: NumField::Files,
                lo: Some(10),
                hi: None
            }
        );
        assert_eq!(
            parse("piece:16MB").unwrap(),
            Node::Range {
                field: NumField::Piece,
                lo: Some(16 << 20),
                hi: Some(16 << 20)
            }
        );
        assert_eq!(
            parse("ext:mkv,.MP4,mkv").unwrap(),
            Node::Ext {
                any: vec!["mkv".into(), "mp4".into()]
            }
        );
        assert_eq!(
            parse("private:no").unwrap(),
            Node::Flag {
                name: "private".into(),
                value: false
            }
        );
        assert_eq!(
            parse("discovered:<7d").unwrap(),
            Node::Date {
                field: DateField::Discovered,
                from: Some(When::Ago(7 * 86_400)),
                to: None
            }
        );
        let jan1 = day_start("2026-01-01").unwrap();
        assert_eq!(jan1, 1_767_225_600);
        assert_eq!(
            parse("discovered:2026-01-01..2026-03-31").unwrap(),
            Node::Date {
                field: DateField::Discovered,
                from: Some(When::At(jan1)),
                to: Some(When::At(day_start("2026-03-31").unwrap() + 86_399))
            }
        );
        let h = "0123456789abcdef0123456789ABCDEF01234567";
        let want = Node::Hash {
            hash: h.to_lowercase(),
        };
        assert_eq!(parse(h).unwrap(), want);
        assert_eq!(parse(&format!("hash:{h}")).unwrap(), want);
        assert_eq!(
            parse(&format!("magnet:?xt=urn:btih:{h}&dn=x")).unwrap(),
            want
        );
    }

    #[test]
    fn helpful_errors() {
        let e = |q: &str| parse(q).unwrap_err().message;
        assert_eq!(e("sise:>1GB"), "unknown field sise: (did you mean size:?)");
        assert_eq!(
            e("file:(res:1080p)"),
            "file:(…) takes words, phrases, name:, path:, ext: and size:"
        );
        assert!(e("file:(file:(x))").starts_with("file:(…) takes"));
        assert_eq!(e("file:"), "file: needs a value");
        assert!(e("type:film").starts_with("type: expects one of movie, tv"));
        assert!(e("has:nope").contains("nfo"));
        assert!(e("cat:vid>1").contains("expects a category"));
        assert!(e("cat:video>100").contains("0–100%"));
        assert_eq!(e("codec:a$b"), "codec: can't read \"a$b\"");
        let sig_help = "sig: use all 16 hex digits of a payload signature, or paste an info hash \
                        (40 hex digits)";
        for bad in [
            "sig:7a9f3c12",
            "sig:7a9f3c12dd0e44b",
            "sig:7a9f3c12dd0e44b10",
            "sig:7a9f3c12dd0e44bz",
            "sig:0123456789abcdef0123456789abcdef0123456",
        ] {
            assert_eq!(e(bad), sig_help, "{bad}");
        }
        assert_eq!(e("sig:"), "sig: needs a value");
        assert!(e("seeders:lots").contains("can't read"));
        assert!(
            e("seeders:5GB").contains("can't read"),
            "a count, not bytes"
        );
        assert!(e("time:25:00").starts_with("time: expects a time of day"));
        assert!(e("time:9:5").starts_with("time: expects"));
        assert!(e("time:..02:00").starts_with("time: expects"));
        assert!(e("time:+1").starts_with("time: expects"));
        assert!(e("seen:soon").contains("can't read"));
        assert!(e("size:huge").contains("can't read"));
        assert!(e("(a b").contains("missing ')'"));
        assert!(e("a b)").contains("unexpected ')'"));
        assert!(e("\"open").contains("unclosed quote"));
        assert!(e("| a").contains("operator"));
        assert!(e("ext:m!k").contains("ext"));
        assert!(e("a*b").contains("'*'"));
        assert!(e("a NEAR/0 b").contains("NEAR"));
        assert!(e("size:5GB..1GB").contains("backwards"));
        assert!(e("/S0[1-9/").contains("regex"));
        let err = parse("x sise:1").unwrap_err();
        assert_eq!((err.start, err.end), (2, 7));
    }

    #[test]
    fn swarm_fields() {
        let range = |field, lo, hi| Node::Range { field, lo, hi };
        assert_eq!(
            parse("seeders:>=5").unwrap(),
            range(NumField::Seeders, Some(5), None)
        );
        assert_eq!(
            parse("trackers:>2").unwrap(),
            range(NumField::Trackers, Some(3), None)
        );
        assert_eq!(
            parse("dht:..100").unwrap(),
            range(NumField::Dht, None, Some(100))
        );
        assert_eq!(
            parse("leechers:0").unwrap(),
            range(NumField::Leechers, Some(0), Some(0))
        );
        assert_eq!(
            parse("seen:<24h").unwrap(),
            Node::Date {
                field: DateField::Seen,
                from: Some(When::Ago(86_400)),
                to: None,
            }
        );
        let time = |from, to| Node::TimeOfDay { from, to };
        assert_eq!(parse("time:22:00..02:00").unwrap(), time(1320, 120));
        assert_eq!(parse("time:9..17").unwrap(), time(540, 17 * 60 + 59));
        assert_eq!(parse("time:22:30").unwrap(), time(1350, 1350));
        assert_eq!(parse("time:7").unwrap(), time(420, 479));
        assert_eq!(time(1320, 179).to_query(), "time:22:00..02:59");
    }

    #[test]
    fn a_bare_resolution_reads_as_its_p_form() {
        // Found by fuzz (query): `res:360` took `360p` as written, which
        // renders and re-parses as `480p`.
        for n in ["240", "360", "480", "576", "720", "1080", "2160", "999"] {
            let bare = parse(&format!("res:{n}")).unwrap();
            assert_eq!(bare, parse(&format!("res:{n}p")).unwrap(), "res:{n}");
            assert_eq!(parse(&bare.to_query()).unwrap(), bare, "res:{n}");
        }
        let fuzzed = parse("\n\n!!?\nres:360\n").unwrap();
        assert_eq!(parse(&fuzzed.to_query()).unwrap(), fuzzed);
        // Also found by fuzz (query): 64 digits passed the 64-byte limit,
        // then rendered as 65 bytes with their `p`, which didn't parse
        // back. The limit applies to the stored form, either spelling.
        // An empty part of a list is no resolution: refused, as for
        // every other key (`codec:x265,`), not read as "p".
        for empty in ["res:720,", "res:,720", "res:,", "res:"] {
            assert!(parse(empty).is_err(), "{empty}");
        }
        let digits = "4".repeat(63) + "5";
        assert!(parse(&format!("res:{digits}")).is_err());
        assert!(parse(&format!("res:{digits}p")).is_err());
        let fits = &digits[1..];
        assert_eq!(
            parse(&format!("res:{fits}")).unwrap(),
            parse(&format!("res:{fits}p")).unwrap()
        );
        let raw = "<\u{1}\u{1}\u{d} \u{0}. ! res:4444444444444444444444444444444444444444444444444444444444444445\u{a}!NR\u{5}\u{5}\u{0}3\u{0}\u{1e}\u{0}\u{0}";
        assert!(raw.contains(&format!("res:{digits}\n")));
        if let Ok(ast) = parse(raw) {
            assert_eq!(parse(&ast.to_query()).unwrap(), ast, "{raw:?}");
        }
    }

    #[test]
    fn enrichment_fields() {
        let tag = |key, any: &[&str]| Node::Tag {
            key,
            any: any.iter().map(|s| s.to_string()).collect(),
        };
        // Values land on the stored form, as the parser reads them.
        assert_eq!(parse("codec:x265").unwrap(), tag(TagKey::Codec, &["h265"]));
        assert_eq!(parse("res:4K").unwrap(), tag(TagKey::Res, &["2160p"]));
        assert_eq!(parse("res:1080").unwrap(), tag(TagKey::Res, &["1080p"]));
        assert_eq!(parse("hdr:dovi").unwrap(), tag(TagKey::Hdr, &["dv"]));
        assert_eq!(parse("audio:DD+").unwrap(), tag(TagKey::Audio, &["eac3"]));
        assert_eq!(
            parse("lang:french,fr,multi").unwrap(),
            tag(TagKey::Lang, &["fr", "multi"])
        );
        assert_eq!(
            parse("type:Movie,tv").unwrap(),
            tag(TagKey::Type, &["movie", "tv"])
        );
        assert_eq!(parse("group:NTb").unwrap(), tag(TagKey::Group, &["ntb"]));
        assert_eq!(parse("has:nfo").unwrap(), tag(TagKey::Has, &["nfo"]));
        assert_eq!(
            parse("hidden:yes").unwrap(),
            Node::Flag {
                name: "hidden".into(),
                value: true
            }
        );
        assert_eq!(parse("type:Adult").unwrap(), tag(TagKey::Type, &["adult"]));
        assert_eq!(
            parse("adult:scene,VR").unwrap(),
            tag(TagKey::Adult, &["scene", "vr"])
        );
        assert!(
            parse("adult:nope")
                .unwrap_err()
                .message
                .contains("scene, movie")
        );
        assert_eq!(
            parse("resolved:files").unwrap(),
            tag(TagKey::Resolved, &["files"])
        );
        assert_eq!(
            parse("ambiguous:yes").unwrap(),
            Node::Flag {
                name: "ambiguous".into(),
                value: true
            }
        );
        assert_eq!(
            parse("title:\"dark knight\"").unwrap(),
            Node::Phrase {
                field: TextField::Title,
                text: "dark knight".into()
            }
        );
        let range = |field, lo, hi| Node::Range { field, lo, hi };
        assert_eq!(
            parse("year:2019..2021").unwrap(),
            range(NumField::Year, Some(2019), Some(2021))
        );
        assert_eq!(
            parse("s:2").unwrap(),
            range(NumField::Season, Some(2), Some(2))
        );
        assert_eq!(
            parse("e:>5").unwrap(),
            range(NumField::Episode, Some(6), None)
        );
        assert_eq!(
            parse("junk:<20").unwrap(),
            range(NumField::Junk, None, Some(19))
        );
        let share = |by, lo, hi| Node::Share {
            by,
            cat: "video".into(),
            lo,
            hi,
        };
        assert_eq!(
            parse("cat:video>=80%").unwrap(),
            share(ShareBy::Count, 80, 100)
        );
        assert_eq!(parse("cat:video=0").unwrap(), share(ShareBy::Count, 0, 0));
        assert_eq!(parse("cat:VIDEO").unwrap(), share(ShareBy::Count, 1, 100));
        assert_eq!(
            parse("bytes:video>90%").unwrap(),
            share(ShareBy::Bytes, 91, 100)
        );
        assert_eq!(
            parse("bytes:video=10..50").unwrap(),
            share(ShareBy::Bytes, 10, 50)
        );
        assert_eq!(
            parse("cat:video<=100").unwrap(),
            share(ShareBy::Count, 0, 100)
        );
    }

    #[test]
    fn stored_values_normalise_to_themselves() {
        // Every value the release parser stores must query as itself, or
        // a facet the UI offers would match nothing.
        for (key, values) in [
            (
                TagKey::Res,
                &[
                    "480p", "576p", "720p", "1080i", "1080p", "1440p", "2160p", "4320p",
                ][..],
            ),
            (
                TagKey::Codec,
                &["h264", "h265", "av1", "vp9", "xvid", "divx", "mpeg2", "vc1"],
            ),
            (TagKey::Hdr, &["hdr", "hdr10", "hdr10+", "dv", "hlg"]),
            (
                TagKey::Audio,
                &[
                    "aac",
                    "ac3",
                    "eac3",
                    "dts",
                    "dts-hd",
                    "dts-hd-ma",
                    "dts-x",
                    "truehd",
                    "atmos",
                    "flac",
                    "mp3",
                    "opus",
                    "lpcm",
                    "alac",
                    "vorbis",
                ],
            ),
            (TagKey::Lang, &["en", "fr", "de", "ru", "ja", "multi"]),
        ] {
            for v in values {
                assert_eq!(tag_value(key, v).as_deref(), Some(*v), "{key:?} {v}");
            }
        }
    }

    #[test]
    fn file_clauses() {
        let file = |of| Node::File { of: Box::new(of) };
        assert_eq!(parse("file:sample").unwrap(), file(w("sample")));
        assert_eq!(
            parse("file:\"dark knight\"").unwrap(),
            file(Node::Phrase {
                field: TextField::Any,
                text: "dark knight".into()
            })
        );
        assert_eq!(
            parse("file:(ext:flac size:>50MB)").unwrap(),
            file(Node::And {
                of: vec![
                    Node::Ext {
                        any: vec!["flac".into()]
                    },
                    Node::Range {
                        field: NumField::Size,
                        lo: Some((50 << 20) + 1),
                        hi: None
                    },
                ]
            })
        );
    }

    #[test]
    fn limits() {
        assert!(parse(&"a ".repeat(MAX_CLAUSES)).is_ok());
        assert!(parse(&"a ".repeat(MAX_CLAUSES + 1)).is_err());
        assert!(
            parse(&format!(
                "{}a{}",
                "(".repeat(MAX_DEPTH),
                ")".repeat(MAX_DEPTH)
            ))
            .is_ok()
        );
        assert!(
            parse(&format!(
                "{}a{}",
                "(".repeat(MAX_DEPTH + 1),
                ")".repeat(MAX_DEPTH + 1)
            ))
            .is_err()
        );
        assert!(parse(&"x".repeat(MAX_QUERY_BYTES + 1)).is_err());
    }

    #[test]
    fn sizes_print_in_iec_units() {
        let (k, g, t) = (1u64 << 10, 1u64 << 30, 1u64 << 40);
        let size = |lo, hi| {
            Node::Range {
                field: NumField::Size,
                lo,
                hi,
            }
            .to_query()
        };
        for (lo, hi, text) in [
            (Some(0), Some(0), "size:0"),
            (Some(1), Some(1), "size:1"),
            (Some(k), Some(k), "size:1KiB"),
            (Some(3 << 20), None, "size:>=3MiB"),
            (Some(g), Some(4 * g), "size:1GiB..4GiB"),
            // The brush's bins are `[lo, hi)`: its top edge is one short.
            // `..<` parses but isn't printed yet (stored rule text must read on
            // the release before), so the brush's top edge stays in bytes.
            (Some(g), Some(4 * g - 1), "size:1GiB..4294967295"),
            (None, Some(16 * g - 1), "size:<16GiB"),
            (Some(4 * g + 1), None, "size:>4GiB"),
            (Some(2 * t), None, "size:>=2TiB"),
            (Some(1536 << 20), None, "size:>=1536MiB"),
            (Some(1000), Some(1023), "size:1000..1023"),
            (Some(1025), Some(1500), "size:1025..1500"),
            (Some(0), None, "size:>=0"),
            (None, Some(0), "size:<=0"),
            (Some(1), None, "size:>=1"),
            (None, Some(u64::MAX), "size:<=18446744073709551615"),
            (Some(u64::MAX), None, "size:>=18446744073709551615"),
            (Some(1 << 63), None, "size:>=8388608TiB"),
        ] {
            assert_eq!(size(lo, hi), text, "{lo:?}..{hi:?}");
            let node = parse(text).unwrap();
            assert_eq!(
                node,
                Node::Range {
                    field: NumField::Size,
                    lo,
                    hi
                },
                "{text}"
            );
        }
        // Counts keep plain numbers.
        assert_eq!(parse("files:>1024").unwrap().to_query(), "files:>=1025");
        // `..<` is a range's exclusive top; it can't run below zero or backwards.
        assert!(parse("size:..<0").is_err());
        assert!(parse("size:1GiB..<1GiB").is_err());
        assert!(parse("size:1..<").is_err());
        assert!(parse("cat:video=0..<0").is_err());
        // Counts and shares read it too, though they never print it.
        let year = Node::Range {
            field: NumField::Year,
            lo: Some(2019),
            hi: Some(2020),
        };
        assert_eq!(parse("year:2019..<2021").unwrap(), year);
        assert_eq!(
            parse("bytes:video=10..<50").unwrap(),
            parse("bytes:video=10..49").unwrap()
        );
        let brushed = parse("file:(size:1GiB..<4GiB)").unwrap();
        assert_eq!(brushed.to_query(), "file:(size:1GiB..4294967295)");
    }

    #[test]
    fn provenance_fields() {
        assert_eq!(
            parse("verified:no").unwrap(),
            Node::Verified {
                any: vec![Verified::No]
            }
        );
        assert_eq!(
            parse("verified:yes,no,1").unwrap(),
            Node::Verified {
                any: vec![Verified::Yes, Verified::No]
            },
            "repeats dropped, aliases read"
        );
        assert_eq!(
            parse("verified:imported,yes").unwrap(),
            Node::Verified {
                any: vec![Verified::Imported, Verified::Yes]
            }
        );
        assert_eq!(
            parse("verified:imported").unwrap().to_query(),
            "verified:imported"
        );
        assert!(
            parse("verified:maybe")
                .unwrap_err()
                .message
                .contains("yes, no or imported")
        );
        assert_eq!(
            parse("source:Nyaa,dht,nyaa").unwrap(),
            Node::Source {
                any: vec!["nyaa".into(), "dht".into()]
            }
        );
        assert_eq!(
            parse("network:BT,bt-i2p").unwrap(),
            Node::Network {
                any: vec![Network::Bt, Network::BtI2p]
            }
        );
        assert_eq!(
            parse("source:nyaa network:ipfs").unwrap().to_query(),
            "source:nyaa network:ipfs"
        );
        let too_long = format!("source:{}", "a".repeat(MAX_SOURCE_BYTES + 1));
        for bad in [
            "verified:maybe",
            "verified:",
            "verified:yes,",
            "verified:Imported,",
            "verified:import",
            "source:",
            "source:-x",
            "source:.x",
            "source:a/b",
            "source:é",
            "source:a,,b",
            too_long.as_str(),
            "network:tor",
            "network:",
            "network:bt,",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(parse(&format!("source:{}", "a".repeat(MAX_SOURCE_BYTES))).is_ok());
        let e = parse("network:tor").unwrap_err();
        assert!(e.message.contains("bt, bt-i2p, ed2k, ipfs, usenet"), "{e}");
        // JSON is the API's form.
        let json = serde_json::to_string(&parse("network:bt-i2p verified:no").unwrap()).unwrap();
        assert_eq!(
            json,
            r#"{"op":"and","of":[{"op":"network","any":["bt-i2p"]},{"op":"verified","any":["no"]}]}"#
        );
    }

    #[test]
    fn unverified_items_are_hidden_unless_asked_for() {
        let shown = || Node::Verified {
            any: vec![Verified::Yes, Verified::Imported],
        };
        assert_eq!(Node::All.without_unverified(), shown());
        assert_eq!(
            parse("dark knight")
                .unwrap()
                .without_unverified()
                .to_query(),
            "dark knight verified:yes,imported"
        );
        assert_eq!(
            parse("a | b").unwrap().without_unverified().to_query(),
            "(a | b) verified:yes,imported"
        );
        // Named anywhere, even negated or under `|`: left as asked.
        for asked in [
            "verified:no",
            "x -verified:yes",
            "(x | verified:no) y",
            "verified:yes,no",
            "verified:imported",
        ] {
            let ast = parse(asked).unwrap();
            assert_eq!(ast.clone().without_unverified(), ast, "{asked}");
        }
        // Once only.
        let once = parse("x").unwrap().without_unverified();
        assert_eq!(once.clone().without_unverified(), once);
        // `hidden:` and `verified:` defaults compose.
        assert_eq!(
            parse("x")
                .unwrap()
                .without_hidden()
                .without_unverified()
                .to_query(),
            "x hidden:no verified:yes,imported"
        );
    }

    #[test]
    fn population_fields_name_only_partial_clauses() {
        let fields = |q: &str| parse(q).unwrap().population_fields();
        assert_eq!(fields("x"), Vec::<&str>::new());
        assert_eq!(fields("verified:no network:bt"), Vec::<&str>::new());
        // `yes` and `imported` together, or neither, are complete while
        // the walk rewrites older `yes` documents; one alone isn't.
        assert_eq!(fields("verified:yes,imported"), Vec::<&str>::new());
        assert_eq!(fields("verified:yes,no,imported"), Vec::<&str>::new());
        assert_eq!(fields("verified:yes"), ["verified"]);
        assert_eq!(fields("x -verified:imported"), ["verified"]);
        assert_eq!(fields("verified:yes,no | verified:imported"), ["verified"]);
        assert_eq!(fields("source:nyaa"), ["source"]);
        assert_eq!(fields("x (y | -source:a) source:b"), ["source"]);
        assert_eq!(
            fields("-sig:0123456789abcdef source:a sig:00000000000000ff"),
            ["payload_sig", "payload_sig_flags", "source"]
        );
        // `sig:<info hash>` reads the reference's `payload_sig` only.
        assert_eq!(
            fields("sig:38a68a3bbc7cdb158e44c404c52c7d1ea6aa2cff"),
            ["payload_sig"]
        );
    }

    #[test]
    fn sig_takes_a_signature_or_an_info_hash() {
        let sig = |q: &str| parse(q).unwrap();
        assert_eq!(
            sig("sig:7A9F3C12DD0E44B1"),
            Node::Sig {
                sig: "7a9f3c12dd0e44b1".into()
            }
        );
        let hash = "38a68a3bbc7cdb158e44c404c52c7d1ea6aa2cff";
        let want = Node::Sig { sig: hash.into() };
        assert_eq!(sig(&format!("sig:{}", hash.to_uppercase())), want);
        assert_eq!(sig(&format!("sig:magnet:?xt=urn:btih:{hash}&dn=x")), want);
        // Only the search index knows it: a filter rule refuses it.
        assert!(sig("-sig:7a9f3c12dd0e44b1").mentions_provenance());
        assert!(sig(&format!("x (y | sig:{hash})")).mentions_provenance());
        assert!(!sig(&format!("hash:{hash}")).mentions_provenance());
        // A regex is run by the search index only (RX-1).
        assert!(sig("x -/cam/").mentions_provenance());
        // Only the pasted-hash form resolves a reference torrent.
        let same = |q: &str| sig(q).mentions_same_payload();
        assert!(same(&format!("sig:{hash}")));
        assert!(same(&format!("-sig:{hash}")));
        assert!(same(&format!("x (y | sig:{hash})")));
        assert!(same(&format!(
            "file:(x) (sig:7a9f3c12dd0e44b1 | sig:{hash})"
        )));
        assert!(!same("sig:7a9f3c12dd0e44b1"));
        assert!(!same("-sig:7a9f3c12dd0e44b1 | x"));
        assert!(!same(&format!("hash:{hash}")));
        assert_eq!(sig_hex(0xff), "00000000000000ff");
        assert_eq!(sig_hex(u64::MAX), "ffffffffffffffff");
    }

    #[test]
    fn round_trips() {
        for q in [
            "dark knight",
            "(batman | joker) -cam",
            "name:\"dark knight\" path:extras",
            "dark NEAR/5 knight",
            "comput* ~knigth",
            "size:>=4GB files:10..20 largest:<=700MB piece:16MB",
            "ext:mkv,mp4 private:no partial:yes",
            "discovered:<7d age:>2w",
            "discovered:2026-01-01..2026-03-31 discovered:2026-02-02 discovered:>2026-01-01",
            "-(a | b) -\"x y\"",
            "hash:0123456789abcdef0123456789abcdef01234567",
            "title:\"dark knight\" title:batman type:movie,tv res:2160p codec:h265",
            "hdr:dv audio:atmos lang:fr group:ntb has:nfo resolved:folder ambiguous:no",
            "year:2019..2021 s:2 e:>=5 junk:<=20",
            "cat:video cat:software=0 bytes:video>=91 cat:audio<=40 bytes:image=10..50",
            "file:(ext:flac size:>50MB) -file:sample file:(\"a b\" | name:co* path:extras)",
            "(x | file:(a -b)) file:(dark NEAR/2 knight)",
            "seeders:>=5 leechers:0 trackers:3..20 dht:<=100 -seeders:0",
            "seen:<24h seen:>2w seen:2026-01-01..2026-03-31 seen:2026-02-02",
            "time:22:00..02:00 time:9..17 time:22:30 (x | time:00:00..00:59)",
            "verified:no verified:yes,no -verified:yes (x | verified:yes)",
            "source:nyaa,dht -source:a.b_c-9 network:bt network:bt-i2p,ed2k,ipfs,usenet",
            "sig:7a9f3c12dd0e44b1 -sig:38a68a3bbc7cdb158e44c404c52c7d1ea6aa2cff",
            // Found by fuzzing: phrase words that look like syntax, a
            // lone `!` before `)`, and a negated NEAR.
            "\"a\" NEAR \"NEAR $*\" NEAR \"x|y\"",
            "!(\"?\"NEAR\n\0m){A",
            "file:res:x file:-y file:NEAR file:~abcd file:res:x* file:(a)",
            "(a ,$!\r!\r) b",
        ] {
            let ast = parse(q).unwrap();
            let text = ast.to_query();
            assert_eq!(parse(&text).unwrap(), ast, "{q} → {text}");
            let json = serde_json::to_string(&ast).unwrap();
            assert_eq!(serde_json::from_str::<Node>(&json).unwrap(), ast);
        }
    }

    /// `parse_bytes` as it was before X-units-typed, frozen: what every
    /// earlier release reads stored text with.
    fn old_parse_bytes(s: &str) -> Option<u64> {
        let lower = s.to_ascii_lowercase();
        let split = lower
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(lower.len());
        let (num, unit) = lower.split_at(split);
        let mult: u64 = match unit {
            "" | "b" => 1,
            "k" | "kb" | "kib" => 1 << 10,
            "m" | "mb" | "mib" => 1 << 20,
            "g" | "gb" | "gib" => 1 << 30,
            "t" | "tb" | "tib" => 1 << 40,
            _ => return None,
        };
        if num.is_empty() || num.matches('.').count() > 1 || num.len() > 20 {
            return None;
        }
        let (int, frac) = num.split_once('.').unwrap_or((num, ""));
        let int: u64 = if int.is_empty() { 0 } else { int.parse().ok()? };
        let mut value = int.checked_mul(mult)?;
        if !frac.is_empty() {
            let digits = frac.len().min(9) as u32;
            let f: u64 = frac[..digits as usize].parse().ok()?;
            value = value.checked_add(f.checked_mul(mult)? / 10u64.pow(digits))?;
        }
        Some(value)
    }

    fn range_of(q: &str, units: Units) -> (Option<u64>, Option<u64>) {
        match parse_with(q, units).unwrap() {
            Node::Range { lo, hi, .. } => (lo, hi),
            n => panic!("{q}: {n:?}"),
        }
    }

    #[test]
    fn typed_units_count_in_thousands_on_size_and_largest() {
        let (k, g, t) = (1_000u64, 1_000_000_000u64, 1_000_000_000_000u64);
        let gib = 1u64 << 30;
        let typed = |q| range_of(q, Units::Typed);
        assert_eq!(typed("size:10GB"), (Some(10 * g), Some(10 * g)));
        assert_eq!(typed("size:10gb"), (Some(10 * g), Some(10 * g)));
        assert_eq!(typed("size:10GiB"), (Some(10 * gib), Some(10 * gib)));
        assert_eq!(typed("size:>=1.5GB"), (Some(1_500_000_000), None));
        assert_eq!(typed("size:<1GB"), (None, Some(g - 1)));
        assert_eq!(typed("size:700MB..2TB"), (Some(700_000_000), Some(2 * t)));
        assert_eq!(typed("largest:>4KB"), (Some(4 * k + 1), None));
        assert_eq!(
            typed("size:1.123456789TB"),
            (Some(1_123_456_789_000), Some(1_123_456_789_000))
        );
        // Single letters, bytes and `piece:` read as stored.
        assert_eq!(typed("size:1G"), (Some(gib), Some(gib)));
        assert_eq!(typed("size:512"), (Some(512), Some(512)));
        assert_eq!(typed("piece:16MB"), (Some(16 << 20), Some(16 << 20)));
        // Counts don't take units under either reading.
        assert!(parse_with("files:1KB", Units::Typed).is_err());
    }

    #[test]
    fn stored_reading_is_the_default_and_unchanged() {
        let gib = 1u64 << 30;
        assert_eq!(Units::default(), Units::Stored);
        assert_eq!(
            parse("size:10GB").unwrap(),
            parse_with("size:10GB", Units::Stored).unwrap()
        );
        assert_eq!(
            range_of("size:10GB", Units::Stored),
            (Some(10 * gib), Some(10 * gib))
        );
        assert_eq!(
            range_of("largest:2TB", Units::Stored),
            (Some(2 << 40), Some(2 << 40))
        );
        for v in [
            "0",
            "1",
            "512",
            "1b",
            "1k",
            "1KB",
            "1kib",
            "1.5G",
            "4gb",
            "700MB",
            "1.5GiB",
            "16TB",
            "0.5t",
            ".5m",
            "1.123456789TB",
            "18446744073709551615",
            "16384TiB",
            "16777216TB",
            "1.2.3GB",
            "GB",
            "1PB",
            "1e9",
            "99999999999999999999GB",
        ] {
            assert_eq!(parse_bytes(v), old_parse_bytes(v), "{v}");
        }
    }

    /// U12's guard: a filter rule stored as `size:<1GB` keeps matching an
    /// item between 1 GB and 1 GiB, as it did before typed units.
    #[test]
    fn stored_rule_size_under_1gb_still_matches_under_1gib() {
        let (lo, hi) = range_of("size:<1GB", Units::Stored);
        assert_eq!((lo, hi), (None, Some((1 << 30) - 1)));
        let item = 1_000_000_500u64; // over 1 GB, under 1 GiB
        assert!(hi.is_some_and(|h| item <= h));
    }

    /// A query a user types now and that gets stored (an alert, a rule
    /// from an AST) is stored as `to_query()`: bytes or IEC units only,
    /// read the same by both readings and by every earlier release.
    #[test]
    fn stored_text_means_the_same_to_every_parser() {
        for q in [
            "size:>10GB",
            "size:<1GB",
            "size:1.5GB..2TB",
            "largest:>=700MB",
            "file:(size:>50MB) largest:1GB..<4GB",
            "size:10GiB piece:16MB size:1KB",
        ] {
            let ast = parse_with(q, Units::Typed).unwrap();
            let stored = ast.to_query();
            assert!(
                !stored.contains("KB")
                    && !stored.contains("MB")
                    && !stored.contains("GB")
                    && !stored.contains("TB"),
                "{q} → {stored}"
            );
            assert_eq!(parse_with(&stored, Units::Stored).unwrap(), ast, "{stored}");
            assert_eq!(parse_with(&stored, Units::Typed).unwrap(), ast, "{stored}");
        }
    }

    #[test]
    fn typed_text_echoes_decimal_sizes() {
        let echo = |q: &str| parse_with(q, Units::Typed).unwrap().to_query_typed();
        assert_eq!(echo("size:>10GB"), "size:>10GB");
        assert_eq!(echo("size:>=10GB"), "size:>=10GB");
        assert_eq!(echo("size:<1GB"), "size:<1GB");
        assert_eq!(echo("size:1GB..<2GB"), "size:1GB..<2GB");
        assert_eq!(echo("size:1.5GB"), "size:1.5GB");
        assert_eq!(echo("size:1500MB"), "size:1.5GB");
        assert_eq!(echo("size:700MB..2TB"), "size:700MB..2TB");
        assert_eq!(echo("largest:>=0.5KB"), "largest:>=500");
        assert_eq!(echo("size:>10GiB"), "size:>10GiB");
        assert_eq!(echo("size:4000KiB"), "size:4000KiB");
        assert_eq!(echo("size:4096KB"), "size:4000KiB");
        assert_eq!(echo("piece:16MB"), "piece:16MiB");
        assert_eq!(
            echo("file:(size:>50MB) -largest:1TB"),
            "file:(size:>50MB) -largest:1TB"
        );
        // The stored printer never writes a decimal unit.
        let ast = parse_with("size:>10GB", Units::Typed).unwrap();
        assert_eq!(ast.to_query(), "size:>9765625KiB");
    }

    /// The echo never outgrows the limit when the stored text fits: past
    /// it, it's the stored text, which reads back the same as typed.
    #[test]
    fn typed_text_past_the_limit_falls_back_to_stored() {
        // The typed-only `a..<b` form can run a byte longer.
        let one = Node::Range {
            field: NumField::Size,
            lo: Some(0),
            hi: Some(1023),
        };
        assert_eq!(one.to_query(), "size:0..1023");
        assert_eq!(one.to_query_typed(), "size:0..<1KiB");
        let many = Node::And { of: vec![one; 157] };
        let stored = many.to_query();
        assert!(stored.len() <= MAX_QUERY_BYTES, "{}", stored.len());
        assert_eq!(many.to_query_typed(), stored);
    }

    #[test]
    fn typed_bytes_text_reads_back() {
        for n in [
            0u64,
            1,
            999,
            1_000,
            1_024,
            1_500,
            4_096_000,
            999_999_999,
            1_000_000_000,
            1_000_000_001,
            1_500_000_000,
            10_737_418_240,
            1_123_456_789_000,
            2_000_000_000_000,
            18_446_744_073_709_551_000,
            u64::MAX,
        ] {
            let text = typed_bytes_text(n);
            assert_eq!(parse_bytes_typed(&text), Some(n), "{n} → {text}");
        }
    }
}
