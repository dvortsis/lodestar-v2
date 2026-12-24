//! A torrent as the index sees it, built from the store's row, file tree
//! and enrichment record.

use lodestar_classify::{Category, Classification, Composition, Record};
use lodestar_metainfo::{InfoHash, Text};
use lodestar_store::identify_sweep::Identified;
use lodestar_store::{FileTree, TorrentRow, flags};
use tantivy::TantivyDocument;
use tantivy::tokenizer::PreTokenizedString;

use crate::population::Generations;
use crate::query::{Network, TagKey, Verified};
use crate::schema::Fields;
use crate::tokenizer::{self, MAX_NAME_TOKENS, Tok};

/// Path tokens per torrent. Huge packs keep their first files' paths; the
/// file index (M3) covers the rest.
pub const MAX_PATH_TOKENS: usize = 20_000;
/// The tokenizing work one torrent's paths may take, for its `path` and
/// `text` fields together ([`tokenizer::Budget`]): about 8 MiB of ASCII
/// paths, far past the point where [`MAX_PATH_TOKENS`] stops a torrent of
/// typical ones.
pub const MAX_PATHS_WORK: usize = 16 << 20;
const MAX_EXT_BYTES: usize = 10;
/// Distinct extensions indexed per torrent: the first this many, in file
/// order. A torrent's files can each have their own. `ext:` and a lone
/// `file:(ext:…)` read this field, so past the cap they match the first
/// this many only; the file index keeps each covered file's own.
pub const MAX_EXTS: usize = 1024;
/// Numbers indexed per span: a `1-1000` episode batch keeps its first
/// 500, a `1900-2020` collection its first 50 years.
const MAX_YEARS: u16 = 50;
const MAX_SEASONS: u16 = 100;
const MAX_EPISODES: u16 = 500;
/// The bytes of a name `name_trigram` covers (plan Q10 (a)): its grams
/// come from the name's first this many bytes, cut back to a character
/// boundary. A longer name also gets [`TRIGRAM_MARKER`], so a match past
/// the prefix still passes every prefilter (`marker OR plan`).
pub const TRIGRAM_PREFIX_BYTES: usize = 96;
/// The term on every name longer than [`TRIGRAM_PREFIX_BYTES`]. It's four
/// characters, so no gram (three) can equal it.
pub const TRIGRAM_MARKER: &str = "\u{0}lng";
/// The tracked field [`trigram_tokens`] fills ([`crate::population`]).
pub(crate) const TRIGRAM_FIELD: &str = "name_trigram";

/// Whether an index built to `gens` writes `name_trigram`: its producer
/// runs at any generation above 0. `search.trigram` off
/// ([`trigram_generations`]) is generation 0, the low-resource mode
/// (X-trigram-switch): no document gets grams, the field is
/// [`crate::Availability::NoProducer`], and `/…/` searches are refused
/// ([`crate::Error::RegexOff`]).
pub(crate) fn trigram_producer(gens: &Generations) -> bool {
    gens.get(TRIGRAM_FIELD) != Some(0)
}

/// This build's generations with the trigram producer on (as shipped) or
/// off (generation 0), as `search.trigram` sets it. Turning it off on an
/// existing index rewrites nothing: grams already written stay until
/// their document is next indexed, and nothing reads them. Turning it
/// back on is a generation change like a producer shipping, so the index
/// backfills every torrent it holds ([`crate::population`]); until that
/// is complete, `/…/` clauses verify every name instead of prefiltering.
pub(crate) fn trigram_generations(on: bool) -> Generations {
    let gens = Generations::current();
    if on {
        gens
    } else {
        gens.with(TRIGRAM_FIELD, 0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentDoc {
    pub id: u64,
    pub name: String,
    /// What the path field indexes: each distinct directory name once,
    /// then every file name (padding files left out). Season packs repeat
    /// their folders in every path; indexing them once keeps the index
    /// within budget (§3).
    pub path_entries: Vec<String>,
    pub exts: Vec<String>,
    pub flags: i64,
    pub size: u64,
    /// The filter's size, where it isn't `size` ([`Fields::filter_size`]).
    pub filter_size: Option<u64>,
    /// The filter's file count, where it isn't `files`
    /// ([`Fields::filter_files`]).
    pub filter_files: Option<u64>,
    pub files: u64,
    pub largest: u64,
    pub piece_len: u64,
    pub discovered_at: i64,
    pub metadata_at: i64,
    /// What enrichment adds; empty until the torrent is enriched.
    pub enriched: DocEnrichment,
    /// Where it came from (§18.6, SRC-3).
    pub provenance: DocProvenance,
    /// v7. The covered files' size buckets and `{ext}:{bucket}` pairs
    /// ([`crate::files::covered_buckets`]).
    pub file_buckets: Vec<u64>,
    pub file_ext_buckets: Vec<String>,
    /// The payload signature of the non-padding file sizes
    /// ([`lodestar_classify::payload::payload_sig`], the one CS-8a reads),
    /// for `sig:`; `None` with no content files. Generation 1 (GS-0).
    pub payload_sig: Option<u64>,
    /// The payload signature the padding flags alone give
    /// ([`lodestar_classify::payload::payload_sig_by_flags`]: every file
    /// the torrent flags as padding left out, whether or not it counts as
    /// padding), which CS-8a also reads; `None` where it's the same as
    /// `payload_sig` or there's no such file. Schema v9.
    pub payload_sig_flags: Option<u64>,
    /// The MinHash band terms of the major file sizes
    /// ([`lodestar_classify::group::band_terms`]), for "similar
    /// payloads"; empty below the major-file threshold and for a partial
    /// stored file list. Generation 1 (GS-2).
    pub group_minhash: Vec<u64>,
}

/// The provenance fields of a document (§18.6): `verified`, `network`
/// and `source`. There's no default: each kind of document says what it
/// is, so one built from claims can't be indexed as verified by
/// omission (SRC-3b builds those).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocProvenance {
    pub verified: Verified,
    pub network: Network,
    /// The plugin ids of the sources that found it, as [`source_term`]
    /// gives them.
    pub sources: Vec<String>,
}

impl DocProvenance {
    /// A stored torrent's: clearnet BitTorrent metadata (`torrents` holds
    /// nothing else, §18.5), `verified` as [`stored_verified`] reads it
    /// from the row, its sources filled in by the indexer.
    pub fn stored_torrent(row: &TorrentRow) -> DocProvenance {
        DocProvenance {
            verified: stored_verified(row.flags, row.info_size, None),
            network: Network::Bt,
            sources: Vec::new(),
        }
    }
}

/// The `flag` term a document carries while its row has
/// [`flags::REMOTE_UNVERIFIED`]: written from `verified` generation 4, and
/// trusted only where the index records that generation or a later one,
/// complete in the snapshot searched
/// (until then `flag:remote_unverified` also matches every import; see
/// `compile`). It isn't one of [`flag_names`], so the API's `flags` and
/// the filter matcher don't change.
pub const REMOTE_UNVERIFIED_TERM: &str = "remote_unverified";

/// The first `verified` generation that writes [`REMOTE_UNVERIFIED_TERM`].
/// An index whose recorded `verified` generation is older (a read-only
/// one serving during a rebuild, say) never trusts the term.
pub const REMOTE_TERM_GENERATION: u32 = 4;

/// Whether a stored torrent's metadata is verified, from its row and,
/// when the indexer has read it, its import record's verification
/// ([`lodestar_store::Store::import_quality`], IMP-1):
///
/// - a row with [`flags::REMOTE_UNVERIFIED`] is `imported`, whatever
///   else it carries: a remote worker fetched it, and the coordinator
///   never hashes a remote record's info dict to its key (the worker
///   parsed it, and the wire format never carries `pieces`, WK-6), so its
///   metadata is the worker's word
///   until WK-13's re-verification clears the flag. Checked first, so an
///   import record saying `verified` can't vouch for it either;
/// - a row that isn't [`flags::IMPORTED`] was fetched from the network
///   and hashed to its key here: `yes`;
/// - an imported row whose import record says `verified` (a network
///   fetch upgraded it): `yes`;
/// - one whose record says anything else (`unknown`, `unverified`,
///   `conflicting`): `imported`, never `yes` by omission;
/// - with no record read, IMP-1's read rule: an imported row with an info
///   dict (`info_size` > 0: a full `.torrent`, a torrent cache's or a
///   refetch's, hashed when stored) is `yes`, one without (another
///   indexer's database: Magnetico, bitmagnet) `imported`.
///
/// A stored torrent is never `no`: that's the unverified tier's. The
/// no-record branch is IMP-1's read rule as `lodestar_store::import`
/// applies it without a quality row; the two must change together.
pub fn stored_verified(
    row_flags: i64,
    info_size: u64,
    record: Option<lodestar_store::import::Verification>,
) -> Verified {
    use lodestar_store::import::Verification;
    if row_flags & flags::REMOTE_UNVERIFIED != 0 {
        return Verified::Imported;
    }
    if row_flags & flags::IMPORTED == 0 {
        return Verified::Yes;
    }
    match record {
        Some(Verification::Verified) => Verified::Yes,
        Some(_) => Verified::Imported,
        None if info_size > 0 => Verified::Yes,
        None => Verified::Imported,
    }
}

/// A source plugin's id as `source:` indexes it, or `None` when it can't
/// be one ([`crate::query::source_value`]): such a source isn't
/// searchable by name. The query parser reads values the same way, so
/// every indexed term can be asked for.
pub fn source_term(plugin: &str) -> Option<String> {
    crate::query::source_value(plugin)
}

/// The enrichment fields of a document (§6, §8).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocEnrichment {
    /// The effective title, then the alternative titles.
    pub titles: Vec<String>,
    /// `key:value` terms (see [`TagKey`]).
    pub tags: Vec<String>,
    pub years: Vec<u64>,
    pub seasons: Vec<u64>,
    pub episodes: Vec<u64>,
    pub junk: u64,
    pub ambiguous: bool,
    /// Non-zero shares as (category, % of files, % of bytes).
    pub shares: Vec<(Category, u8, u8)>,
    /// v7. [`title_identity`] of the record.
    pub title_identity: Option<u64>,
}

impl DocEnrichment {
    /// Every field, as the index stores them.
    pub fn new(record: &Record, comp: Option<&Composition>) -> DocEnrichment {
        DocEnrichment {
            title_identity: title_identity(record),
            ..DocEnrichment::without_identity(record, comp)
        }
    }

    /// Every field but [`DocEnrichment::title_identity`].
    fn without_identity(record: &Record, comp: Option<&Composition>) -> DocEnrichment {
        let mut e = DocEnrichment {
            junk: u64::from(record.junk.score),
            ambiguous: record.ambiguous,
            ..DocEnrichment::default()
        };
        e.titles.extend(record.release("title").map(str::to_owned));
        e.titles
            .extend(record.release_all("alt").map(str::to_owned));
        let mut tag = |key: TagKey, value: &str| {
            let t = format!("{}:{}", key.as_str(), value.to_lowercase());
            if !e.tags.contains(&t) {
                e.tags.push(t);
            }
        };
        tag(TagKey::Type, record.content_type.as_str());
        if let Some(k) = record.adult_kind {
            tag(TagKey::Adult, k.as_str());
        }
        for (key, field) in [
            (TagKey::Res, "res"),
            (TagKey::Hdr, "hdr"),
            (TagKey::Codec, "vcodec"),
            (TagKey::Audio, "acodec"),
            (TagKey::Lang, "lang"),
        ] {
            // Lists are comma-joined in the record.
            for v in record.release_all(field).flat_map(|v| v.split(", ")) {
                tag(key, v);
            }
        }
        if let Some(g) = record.release("group") {
            tag(TagKey::Group, g);
        }
        for name in record.structure.names() {
            tag(TagKey::Has, name);
        }
        if let Some(r) = record.resolved {
            tag(TagKey::Resolved, r.as_str());
        }
        e.years = numbers(record.release_all("year"), MAX_YEARS);
        e.seasons = numbers(record.release_all("season"), MAX_SEASONS);
        e.episodes = numbers(
            record
                .release_all("episode")
                .chain(record.release_all("absolute")),
            MAX_EPISODES,
        );
        if let Some(c) = comp {
            for cat in Category::ALL {
                let (count, bytes) = (c.pct_count(cat), c.pct_bytes(cat));
                if count > 0 || bytes > 0 {
                    e.shares.push((cat, count, bytes));
                }
            }
        }
        e
    }
}

/// The enrichment a filter rule reads: every field of [`DocEnrichment`] but
/// the title identity, which no rule reads and which takes the title through
/// the tokenizer. A type of its own, so it's never indexed as a document's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleEnrichment(DocEnrichment);

impl RuleEnrichment {
    pub fn new(record: &Record, comp: Option<&Composition>) -> RuleEnrichment {
        RuleEnrichment(DocEnrichment::without_identity(record, comp))
    }
}

impl std::ops::Deref for RuleEnrichment {
    type Target = DocEnrichment;

    fn deref(&self) -> &DocEnrichment {
        &self.0
    }
}

/// [`DocEnrichment::titles`] of `c`'s record, without making it. A test
/// compares the two.
pub fn class_titles(c: &Classification) -> impl Iterator<Item = &str> {
    let r = &c.title.release;
    let title = Some(r.title.as_str()).filter(|t| !t.is_empty());
    title
        .into_iter()
        .chain(r.alt_titles.iter().map(String::as_str))
}

/// What [`DocEnrichment::tags`] of `c`'s record are made of, each key with
/// its value as it is there before it's lowercased, repeats included, and
/// no text made for them. A test compares the two.
pub fn class_tags(c: &Classification, mut tag: impl FnMut(TagKey, &str)) {
    let r = &c.title.release;
    tag(TagKey::Type, c.content_type.as_str());
    if let Some(k) = c.adult_kind {
        tag(TagKey::Adult, k.as_str());
    }
    let mut list = |key: TagKey, value: &str| value.split(", ").for_each(|v| tag(key, v));
    if let Some(v) = r.resolution {
        list(TagKey::Res, v.as_str());
    }
    r.hdr.iter().for_each(|v| list(TagKey::Hdr, v.as_str()));
    if let Some(v) = r.video_codec {
        list(TagKey::Codec, v.as_str());
    }
    r.audio.iter().for_each(|v| list(TagKey::Audio, v.as_str()));
    r.languages.iter().for_each(|v| list(TagKey::Lang, v));
    if let Some(g) = &r.group {
        tag(TagKey::Group, g);
    }
    for name in c.structure.names() {
        tag(TagKey::Has, name);
    }
    if let Some(v) = c.title.resolved {
        tag(TagKey::Resolved, v.as_str());
    }
}

/// Alternative titles from identification answers indexed per torrent,
/// at most (plan §4.3 ENR-11; a claim keeps up to 32). The record's own
/// titles don't count toward it.
pub const MAX_IDENTIFIED_TITLES: usize = 8;

impl DocEnrichment {
    /// Adds what the torrent's served identification answers say
    /// (ENR-11; [`Store::served_identifications`] decides which may be
    /// served): each answer's external ids as `scheme:value` tag terms
    /// ([`TagKey::IDS`]), and up to [`MAX_IDENTIFIED_TITLES`] of their
    /// canonical and alternative titles that the record doesn't already
    /// have, ranked by [`title_rank`].
    ///
    /// Nothing is added to a torrent with no record yet, or one that's
    /// Adult by its record: an identification is never looked up for an
    /// Adult item (ENR-10), so one here is stale, and Adult items carry
    /// no external ids.
    ///
    /// [`Store::served_identifications`]: lodestar_store::Store::served_identifications
    pub fn identify(&mut self, answers: &[Identified]) {
        let adult = self
            .tags
            .iter()
            .any(|t| t == "type:adult" || t.starts_with("adult:"));
        if answers.is_empty() || self.tags.is_empty() || adult {
            return;
        }
        for a in answers {
            for id in &a.ids {
                let Some(key) = TagKey::id(&id.scheme) else {
                    continue;
                };
                let t = format!("{}:{}", key.as_str(), id.value.to_ascii_lowercase());
                if !self.tags.contains(&t) {
                    self.tags.push(t);
                }
            }
        }
        let mut candidates: Vec<(TitleRank, &str)> = Vec::new();
        for a in answers {
            let canonical = a.canonical_title.iter().map(|t| (t.as_str(), None));
            let alts = a
                .alt_titles
                .iter()
                .map(|t| (t.title.as_str(), Some(t.language.as_str())));
            for (order, (title, language)) in canonical.chain(alts).enumerate() {
                candidates.push((title_rank(a, language, order), title));
            }
        }
        candidates.sort_by(|a, b| a.0.cmp(&b.0));
        let mut seen: Vec<String> = self.titles.iter().map(|t| t.to_lowercase()).collect();
        let mut added = 0;
        for (_, title) in candidates {
            if added == MAX_IDENTIFIED_TITLES {
                break;
            }
            let folded = title.to_lowercase();
            if title.trim().is_empty() || seen.contains(&folded) {
                continue;
            }
            seen.push(folded);
            self.titles.push(title.to_owned());
            added += 1;
        }
    }
}

/// How [`DocEnrichment::identify`] orders candidate titles, first
/// first: higher match confidence; the canonical title before the
/// alternatives; then by language: English, then not known (`und`),
/// then the rest by tag; then by source id and the answer's own order.
pub(crate) type TitleRank = (std::cmp::Reverse<u8>, bool, u8, String, u8, usize);

/// [`TitleRank`] of the `order`th title of answer `a` (its canonical
/// title, with no language, first).
pub(crate) fn title_rank(a: &Identified, language: Option<&str>, order: usize) -> TitleRank {
    let (group, tag) = match language {
        None => (0, String::new()),
        Some(l) if l == "en" || l.starts_with("en-") => (0, l.to_owned()),
        Some("und") => (1, String::new()),
        Some(l) => (2, l.to_owned()),
    };
    (
        std::cmp::Reverse(a.confidence),
        language.is_some(),
        group,
        tag,
        a.source.get(),
        order,
    )
}

/// The numbers in rendered spans (`2`, `1-10`), each span capped at
/// `max` numbers, sorted and without repeats.
fn numbers<'a>(spans: impl Iterator<Item = &'a str>, max: u16) -> Vec<u64> {
    let mut out = Vec::new();
    for s in spans {
        let (a, b) = s.split_once('-').unwrap_or((s, s));
        let (Ok(first), Ok(last)) = (a.parse::<u16>(), b.parse::<u16>()) else {
            continue;
        };
        if first > last {
            continue;
        }
        let last = last.min(first.saturating_add(max - 1));
        out.extend((first..=last).map(u64::from));
    }
    out.sort_unstable();
    out.dedup();
    out
}

impl TorrentDoc {
    pub fn new(row: &TorrentRow, tree: &FileTree) -> TorrentDoc {
        let mut dirs: Vec<String> = Vec::new();
        let mut seen_dirs = std::collections::HashSet::new();
        let mut names = Vec::new();
        let mut largest = 0;
        let mut sizes = Vec::with_capacity(tree.files.len());
        let layout = lodestar_store::hold_sig::layout(row.piece_len, row.flags);
        let padding = lodestar_classify::payload::honoured_padding(&tree.files, layout);
        // What the flags alone leave as content: CS-8a's second reading.
        let by_flags: Vec<u64> = tree
            .files
            .iter()
            .zip(&padding)
            .filter(|(f, p)| !**p && !f.is_padding())
            .map(|(f, _)| f.size)
            .collect();
        let content = tree.files.iter().zip(padding).filter(|(_, p)| !p);
        for (f, _) in content {
            largest = largest.max(f.size);
            sizes.push(f.size);
            let segments: Vec<String> = f
                .path
                .iter()
                .map(|seg| {
                    Text {
                        raw: seg.clone(),
                        encoding: tree.encoding,
                    }
                    .decode()
                    .into_owned()
                })
                .collect();
            let Some((name, parents)) = segments.split_last() else {
                continue;
            };
            for d in parents {
                if seen_dirs.insert(d.as_str().to_owned()) {
                    dirs.push(d.clone());
                }
            }
            names.push(name.clone());
        }
        let exts = distinct_extensions(names.iter().map(String::as_str));
        // A single-file torrent's file name is usually its name; still
        // indexed, since names and file names can differ.
        dirs.extend(names);
        let (file_buckets, file_ext_buckets) = crate::files::covered_buckets(tree, layout);
        // A partial stored list isn't the payload, so it never confirms
        // as similar: its terms would only take places in other
        // torrents' candidate windows (the runner's review, O2).
        let group_minhash = if row.flags & flags::FILES_PARTIAL == 0 {
            lodestar_classify::group::band_terms(&sizes)
        } else {
            Vec::new()
        };
        // Without the whole list (a partial one, or one the store refused,
        // which comes empty) the stated size stands.
        let whole = row.flags & flags::FILES_PARTIAL == 0 && !tree.files.is_empty();
        let filter_size = whole
            .then(|| sizes.iter().fold(0u64, |n, s| n.saturating_add(*s)))
            .filter(|n| *n != row.size);
        // The filter counts what's listed, whole or not.
        let filter_files = Some(sizes.len() as u64).filter(|n| *n != row.file_count);
        let payload_sig = lodestar_classify::payload::payload_sig_of_sizes(sizes);
        TorrentDoc {
            id: row.id as u64,
            name: row.name.clone(),
            path_entries: dirs,
            exts,
            flags: row.flags,
            size: row.size,
            filter_size,
            files: row.file_count,
            filter_files,
            largest,
            piece_len: row.piece_len,
            discovered_at: row.discovered_at,
            metadata_at: row.metadata_at,
            enriched: DocEnrichment::default(),
            provenance: DocProvenance::stored_torrent(row),
            file_buckets,
            file_ext_buckets,
            payload_sig_flags: lodestar_classify::payload::payload_sig_of_sizes(by_flags)
                .filter(|s| Some(*s) != payload_sig),
            payload_sig,
            group_minhash,
        }
    }

    /// The document as this build writes it, `name_trigram` included.
    pub fn to_document(&self, f: &Fields) -> TantivyDocument {
        self.document(f, true)
    }

    /// [`TorrentDoc::to_document`] for an index built to `gens`: without
    /// `name_trigram` when its producer is off ([`trigram_producer`]),
    /// every other field the same.
    pub fn to_document_for(&self, f: &Fields, gens: &Generations) -> TantivyDocument {
        self.document(f, trigram_producer(gens))
    }

    fn document(&self, f: &Fields, trigrams: bool) -> TantivyDocument {
        let mut d = TantivyDocument::new();
        d.add_u64(f.id, self.id);
        d.add_text(f.name, &self.name);
        let (path, text) = path_fields(
            &self.name,
            &self.path_entries,
            &mut tokenizer::Budget::new(MAX_PATHS_WORK),
        );
        d.add_pre_tokenized_text(f.path, path);
        d.add_pre_tokenized_text(f.text, text);
        for e in &self.exts {
            d.add_text(f.ext, e);
        }
        for name in flag_names(self.flags) {
            d.add_text(f.flag, name);
        }
        // Index-only, like `ambiguous`: a remote worker's find the
        // coordinator never hashed (`verified` generation 4), so an API
        // key's view can take imports back and still leave it out.
        if self.flags & flags::REMOTE_UNVERIFIED != 0 {
            d.add_text(f.flag, REMOTE_UNVERIFIED_TERM);
        }
        let e = &self.enriched;
        if e.ambiguous {
            d.add_text(f.flag, "ambiguous");
        }
        for t in &e.titles {
            d.add_text(f.title, t);
        }
        let stems = title_stems(&e.titles);
        if !stems.is_empty() {
            d.add_text(f.title_stem, stems.join(" "));
        }
        for t in &e.tags {
            d.add_text(f.tag, t);
        }
        // The file categories present, for the category facet: one pass
        // over the tag column instead of ten share columns.
        for (cat, count, _) in &e.shares {
            if *count > 0 {
                d.add_text(
                    f.tag,
                    format!("{}:{}", crate::facets::CATEGORY_TAG, cat.as_str()),
                );
            }
        }
        for (field, values) in [
            (f.year, &e.years),
            (f.season, &e.seasons),
            (f.episode, &e.episodes),
        ] {
            for v in values {
                d.add_u64(field, *v);
            }
        }
        if let Some(id) = e.title_identity {
            // v10: a 32-bit term, checked against `group_key` (`key`).
            d.add_u64(f.title_identity, f.key_term(id));
            // GS-2b: the same value in the column collapse reads (plan
            // Q8: one identity rule).
            d.add_u64(f.group_key, id);
        }
        // `years` is sorted.
        if let Some(y) = e.years.first() {
            d.add_u64(f.release_year, *y);
        }
        d.add_u64(f.junk, e.junk);
        for (cat, count, bytes) in &e.shares {
            if *count > 0 {
                d.add_u64(f.cat_count[cat.index()], u64::from(*count));
            }
            if *bytes > 0 {
                d.add_u64(f.cat_bytes[cat.index()], u64::from(*bytes));
            }
        }
        d.add_u64(f.size, self.size);
        if let Some(size) = self.filter_size {
            d.add_u64(f.filter_size, size);
        }
        d.add_u64(f.files, self.files);
        if let Some(files) = self.filter_files {
            d.add_u64(f.filter_files, files);
        }
        d.add_u64(f.largest, self.largest);
        d.add_u64(f.piece_len, self.piece_len);
        d.add_i64(f.discovered, self.discovered_at);
        d.add_i64(f.metadata, self.metadata_at);
        let p = &self.provenance;
        d.add_text(f.verified, p.verified.as_str());
        d.add_text(f.network, p.network.as_str());
        for s in &p.sources {
            d.add_text(f.source, s);
        }
        for b in &self.file_buckets {
            d.add_u64(f.file_bucket, *b);
        }
        for t in &self.file_ext_buckets {
            d.add_text(f.file_ext_bucket, t);
        }
        if let Some(sig) = self.payload_sig {
            d.add_u64(f.payload_sig, sig);
            // v10: its 32-bit term, checked against the column (`key`).
            // An older index's `payload_sig` is its own term.
            if f.narrow_keys {
                d.add_u64(f.payload_sig_key, f.key_term(sig));
            }
        }
        // Full width: a rare field with no column to check a narrow
        // term against.
        if let Some(sig) = self.payload_sig_flags {
            d.add_u64(f.payload_sig_flags, sig);
        }
        // v10: 32-bit terms; a band match is a candidate the caller
        // confirms on the stored sizes.
        for band in &self.group_minhash {
            d.add_u64(f.group_minhash, f.key_term(*band));
        }
        if trigrams && let Some(grams) = trigram_tokens(&self.name) {
            d.add_pre_tokenized_text(f.name_trigram, grams);
        }
        d
    }
}

/// The `name_trigram` tokens of `name` (generation 1, RX-1): the grams
/// [`crate::schema::trigram_analyzer`] makes of its first
/// [`TRIGRAM_PREFIX_BYTES`], plus [`TRIGRAM_MARKER`] when the name is
/// longer. `None` for a name too short to have a gram. The regex planner
/// (`crate::regex`) folds the same way, so a name a pattern matches
/// within the prefix has every gram the plan asks for.
pub fn trigram_tokens(name: &str) -> Option<PreTokenizedString> {
    use tantivy::tokenizer::{Token, TokenStream};
    let mut cut = name.len().min(TRIGRAM_PREFIX_BYTES);
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    let prefix = &name[..cut];
    let mut tokens: Vec<Token> = Vec::new();
    // Built once per thread, not per document.
    thread_local! {
        static ANALYZER: std::cell::RefCell<tantivy::tokenizer::TextAnalyzer> =
            std::cell::RefCell::new(crate::schema::trigram_analyzer());
    }
    ANALYZER.with_borrow_mut(|analyzer| {
        let mut stream = analyzer.token_stream(prefix);
        while stream.advance() {
            tokens.push(stream.token().clone());
        }
    });
    if cut < name.len() {
        tokens.push(Token {
            offset_from: cut,
            offset_to: name.len(),
            position: tokens.len(),
            text: TRIGRAM_MARKER.to_owned(),
            position_length: 1,
        });
    }
    (!tokens.is_empty()).then(|| PreTokenizedString {
        text: prefix.to_owned(),
        tokens,
    })
}

/// A torrent's title identity (B13, `docs/decisions/2026-10-22-B13.md`):
/// the effective title's words as search's tokenizer folds them (its
/// parts, so `Spider-Man`, `Spider Man` and `SpiderMan` are all
/// `spider man`), and the sorted, distinct `year`, `season`, `episode`
/// and `absolute` spans as the record renders them, an absent set a value
/// of its own. Two torrents are versions of one work when theirs are
/// equal. The one definition: `api::compare` builds the identity it shows
/// and compares from it, and [`title_identity`] hashes it (B13b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleIdentityParts {
    pub title_words: Vec<String>,
    pub years: Vec<String>,
    pub seasons: Vec<String>,
    pub episodes: Vec<String>,
    pub absolute: Vec<String>,
}

impl TitleIdentityParts {
    /// The identity as one term (v7's `title_identity`): FNV-1a over the
    /// words and each span set in turn, so it's the same in every build.
    /// A collision only over-matches; the parts decide.
    ///
    /// Changing what this hashes, or how, changes every indexed term and
    /// every `group_key` value (GS-2b writes the same hash to both, in
    /// `TorrentDoc::to_document`): bump both
    /// `population::GENERATIONS["title_identity"]` **and**
    /// `["group_key"]` in the same change, so indexes backfill both,
    /// Siblings use the window meanwhile instead of narrowing by stale
    /// terms (B13b), and collapse answers ungrouped instead of mixing old
    /// and new keys (GS-3). The pinned values in
    /// `title_identity_follows_b13s_rule` catch such a change.
    pub fn key(&self) -> u64 {
        let mut key = self.title_words.join(" ");
        for spans in [&self.years, &self.seasons, &self.episodes, &self.absolute] {
            key.push('\u{1f}');
            key.push_str(&spans.join(","));
        }
        key.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
    }
}

/// `record`'s [`TitleIdentityParts`]; `None` without a parsed title that
/// has any words.
pub fn title_identity_parts(record: &Record) -> Option<TitleIdentityParts> {
    let title_words: Vec<String> = tokenizer::tokenize(record.release("title")?)
        .into_iter()
        .filter(|t| t.kind == tokenizer::TokKind::Part)
        .map(|t| t.text)
        .collect();
    if title_words.is_empty() {
        return None;
    }
    let spans = |k: &str| {
        let mut v: Vec<String> = record.release_all(k).map(str::to_owned).collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    Some(TitleIdentityParts {
        title_words,
        years: spans("year"),
        seasons: spans("season"),
        episodes: spans("episode"),
        absolute: spans("absolute"),
    })
}

/// A torrent's title identity as v7 indexes it: [`TitleIdentityParts::key`]
/// of [`title_identity_parts`], so torrents with one identity share one
/// term. `None` without a title with words.
pub fn title_identity(record: &Record) -> Option<u64> {
    title_identity_parts(record).map(|p| p.key())
}

/// The distinct extensions of `names`, each once, in the order first seen,
/// and at most [`MAX_EXTS`] of them. One pass: what's been seen is looked
/// up in a set.
pub fn distinct_extensions<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for ext in names.filter_map(extension) {
        if out.len() >= MAX_EXTS {
            break;
        }
        if seen.insert(ext.clone()) {
            out.push(ext);
        }
    }
    out
}

/// The lowercased extension of a file name, if it looks like one.
pub fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() || ext.len() > MAX_EXT_BYTES {
        return None;
    }
    ext.chars()
        .all(|c| c.is_ascii_alphanumeric())
        .then(|| ext.to_ascii_lowercase())
}

/// The `path` and `text` fields' token streams (neither field has
/// positions, so they're only numbered for Tantivy's sake):
/// - `path`: every path entry's tokens, the entries joined by newlines;
/// - `text`: the name's tokens, then the entries' tokens, joined the same
///   way.
///
/// Each entry is tokenized once, under `budget`, and `text` reuses its
/// tokens moved past the name's: the same tokens as tokenizing `text`'s
/// entries again. Offsets point into each stream's text.
fn path_fields(
    name: &str,
    paths: &[String],
    budget: &mut tokenizer::Budget,
) -> (PreTokenizedString, PreTokenizedString) {
    struct Entry {
        start: usize,
        toks: std::ops::Range<usize>,
    }
    let mut path_text = String::new();
    let mut toks = Vec::new();
    let mut entries = Vec::new();
    let mut position = 0;
    // Past the budget the loop goes on, adding no tokens, so each field's
    // text stays whole.
    for p in paths {
        if toks.len() >= MAX_PATH_TOKENS {
            break;
        }
        if !path_text.is_empty() {
            path_text.push('\n');
        }
        let start = path_text.len();
        path_text.push_str(p);
        let before = toks.len();
        let cap = MAX_PATH_TOKENS.min(before + MAX_NAME_TOKENS);
        position = tokenizer::tokenize_budgeted(p, position, &mut toks, cap, budget);
        entries.push(Entry {
            start,
            toks: before..toks.len(),
        });
    }

    let mut text = name.to_owned();
    let mut text_toks = Vec::new();
    let shift = tokenizer::tokenize_into(
        name,
        0,
        &mut text_toks,
        MAX_PATH_TOKENS.min(MAX_NAME_TOKENS),
    );
    for (p, entry) in paths.iter().zip(&entries) {
        if text_toks.len() >= MAX_PATH_TOKENS {
            break;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        let start = text.len();
        text.push_str(p);
        // The entry's tokens up to the cap `text` reaches first: tokenizing
        // with a lower cap gives a prefix of the same tokens.
        let room = MAX_NAME_TOKENS.min(MAX_PATH_TOKENS - text_toks.len());
        let take = entry.toks.len().min(room);
        text_toks.extend(
            toks[entry.toks.start..entry.toks.start + take]
                .iter()
                .map(|t| Tok {
                    from: t.from + start,
                    to: t.to + start,
                    position: t.position + shift,
                    ..t.clone()
                }),
        );
    }

    for entry in &entries {
        for t in &mut toks[entry.toks.clone()] {
            t.from += entry.start;
            t.to += entry.start;
        }
    }
    let stream = |text: String, toks: Vec<Tok>| PreTokenizedString {
        text,
        tokens: toks.into_iter().map(tokenizer::to_tantivy).collect(),
    };
    (stream(path_text, toks), stream(text, text_toks))
}

/// The `flag:` keywords. Names are part of the query language.
pub fn flag_names(bits: i64) -> impl Iterator<Item = &'static str> {
    const NAMES: &[(i64, &str)] = &[
        (flags::PRIVATE, "private"),
        (flags::V2, "v2"),
        (flags::HYBRID, "hybrid"),
        (flags::PADDING, "padding"),
        (flags::SYMLINKS, "symlinks"),
        (flags::IMPORTED, "imported"),
        (flags::BACKFILL, "backfill"),
        (flags::FILES_PARTIAL, "files_partial"),
        (flags::SINGLE_FILE, "single_file"),
        (flags::WARNINGS, "warnings"),
        (flags::PRIVATE_SOURCE, "private_source"),
        (flags::HIDDEN, "hidden"),
        (flags::DEMOTED, "demoted"),
        (flags::FLAGGED, "flagged"),
    ];
    NAMES
        .iter()
        .filter(move |(bit, _)| bits & bit != 0)
        .map(|(_, n)| *n)
}

/// The distinct light stems of the titles' words, in first-seen order.
fn title_stems(titles: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in titles {
        for tok in crate::tokenizer::tokenize(t) {
            if tok.kind == crate::tokenizer::TokKind::Compound {
                continue;
            }
            if let Some(stem) = crate::stem::light_stem(&tok.text)
                && !out.contains(&stem)
            {
                out.push(stem);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    fn record(release: &[(&str, &str)]) -> Record {
        let mut r = Record::decode(b"e1\ntype\tother").expect("a bare record");
        r.release = release
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        r
    }

    /// The enrichment for rules differs from the index's in the title
    /// identity alone.
    #[test]
    fn the_enrichment_for_rules_has_all_but_the_title_identity() {
        let r = record(&[
            ("title", "Spider-Man"),
            ("alt", "Another Title"),
            ("year", "2002"),
            ("season", "1-2"),
            ("episode", "3"),
            ("res", "1080p"),
            ("lang", "de, en"),
            ("group", "GRP"),
        ]);
        let (index, rules) = (
            DocEnrichment::new(&r, None),
            RuleEnrichment::new(&r, None).0,
        );
        assert_eq!(index.title_identity, title_identity(&r));
        assert!(index.title_identity.is_some());
        assert_eq!(rules.title_identity, None);
        let title_identity = index.title_identity;
        assert_eq!(
            index,
            DocEnrichment {
                title_identity,
                ..rules
            }
        );
    }

    /// One term per title identity, as B13 compares them: spelling
    /// variants and alternative titles fold together; a missing year, a
    /// season pack and absolute numbering each stay apart; no title, or
    /// one without words, has none. The value is fixed across builds.
    #[test]
    /// Pins the identity's hash. A change here must bump both
    /// `GENERATIONS["title_identity"]` and `["group_key"]`: `to_document`
    /// writes this one value to both fields (see [`TitleIdentityParts::key`]).
    fn title_identity_follows_b13s_rule() {
        let id = |r: &[(&str, &str)]| title_identity(&record(r));
        let base = id(&[("title", "Spider-Man"), ("year", "2002")]);
        assert!(base.is_some());
        for same in [
            &[("title", "Spider Man"), ("year", "2002")][..],
            &[("title", "SpiderMan"), ("year", "2002"), ("year", "2002")],
            &[("title", "spider-man"), ("year", "2002"), ("alt", "Other")],
        ] {
            assert_eq!(id(same), base, "{same:?}");
        }
        for other in [
            &[("title", "Spider-Man")][..],
            &[("title", "Spider-Man"), ("year", "2004")],
            &[("title", "Spider-Man 2"), ("year", "2002")],
            &[("title", "Spider-Man"), ("year", "2002"), ("season", "1")],
        ] {
            assert_ne!(id(other), base, "{other:?}");
        }
        assert_ne!(
            id(&[("title", "Show"), ("episode", "2")]),
            id(&[("title", "Show"), ("absolute", "2")])
        );
        assert_ne!(
            id(&[("title", "Show"), ("season", "1")]),
            id(&[("title", "Show"), ("season", "1"), ("episode", "1")])
        );
        assert_eq!(
            id(&[("title", "Show"), ("season", "1-2"), ("season", "1")]),
            id(&[("title", "Show"), ("season", "1"), ("season", "1-2")])
        );
        assert_eq!(id(&[("year", "2002")]), None);
        assert_eq!(id(&[("title", "--")]), None);
        // FNV-1a of "show\x1f\x1f\x1f\x1f": a build can't change it.
        assert_eq!(id(&[("title", "Show")]), Some(0xf42e_4ea2_e59f_9558));
        // With spans, each set sorted and joined by `,` in its own slot
        // (B13b: Siblings narrow by this term, so a changed encoding
        // must bump the field's generation, or versions go unfound).
        // FNV-1a of "spider man\x1f2002\x1f\x1f\x1f".
        assert_eq!(
            id(&[("title", "Spider-Man"), ("year", "2002")]),
            Some(0xb200_e236_36b4_b7e0)
        );
        // "show\x1f\x1f1\x1f1-3,5\x1f": a season and a multi-value
        // episode set, given out of order.
        assert_eq!(
            id(&[
                ("title", "Show"),
                ("season", "1"),
                ("episode", "5"),
                ("episode", "1-3")
            ]),
            Some(0x1ebd_7def_f83f_e767)
        );
        // "show\x1f\x1f\x1f\x1f12": absolute numbering in the last slot.
        assert_eq!(
            id(&[("title", "Show"), ("absolute", "12")]),
            Some(0x1e2d_98f2_72dc_ea3b)
        );
    }

    use super::*;

    #[test]
    fn extensions() {
        assert_eq!(extension("Movie.2019.MKV").as_deref(), Some("mkv"));
        assert_eq!(extension("archive.part01.rar").as_deref(), Some("rar"));
        assert_eq!(extension(".hidden"), None);
        assert_eq!(extension("noext"), None);
        assert_eq!(extension("weird.ex t"), None);
        assert_eq!(extension("x.abcdefghijk"), None);
    }

    /// Each extension once, in the order first seen. Checked against a
    /// plain reference on names that repeat, differ only in case, or have
    /// no extension.
    #[test]
    fn distinct_extensions_are_each_kept_once_in_file_order() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for round in 0..200 {
            let kinds = 1 + (next() % 40) as usize;
            let names: Vec<String> = (0..(next() % 300))
                .map(|i| match next() % 6 {
                    0 => format!("file{i}"),
                    1 => format!("file{i}.E{}", next() as usize % kinds),
                    2 => format!(".hidden{i}"),
                    _ => format!("dir.name{i}.e{}", next() as usize % kinds),
                })
                .collect();
            let mut want: Vec<String> = Vec::new();
            for ext in names.iter().filter_map(|n| extension(n)) {
                if !want.contains(&ext) {
                    want.push(ext);
                }
            }
            let got = distinct_extensions(names.iter().map(String::as_str));
            assert_eq!(got, want, "round {round}");
        }
        assert!(distinct_extensions(std::iter::empty()).is_empty());
    }

    /// However many extensions the files have, a torrent indexes at most
    /// [`MAX_EXTS`], the first in file order; repeats past that change
    /// nothing.
    #[test]
    fn distinct_extensions_stop_at_the_cap() {
        let names: Vec<String> = (0..MAX_EXTS * 3)
            .map(|i| format!("f.x{i}"))
            .chain(["again.x0".to_string(), "new.zzz".to_string()])
            .collect();
        let got = distinct_extensions(names.iter().map(String::as_str));
        assert_eq!(got.len(), MAX_EXTS);
        assert_eq!(
            (got[0].as_str(), got[MAX_EXTS - 1].as_str()),
            ("x0", "x1023")
        );
        assert!(!got.contains(&"zzz".to_string()));
        // At the cap nothing is left out.
        let few = distinct_extensions(names[..MAX_EXTS].iter().map(String::as_str));
        assert_eq!(few.len(), MAX_EXTS);
    }

    /// At the boundary: 1,024 distinct extensions are all kept, and with
    /// 1,025 the one left out is the last first seen in file order.
    #[test]
    fn the_extension_first_seen_last_is_the_one_left_out() {
        assert_eq!(MAX_EXTS, 1024);
        let name = |i: usize| format!("f{i}.x{i}");
        let at: Vec<String> = (0..MAX_EXTS).map(name).collect();
        let kept = distinct_extensions(at.iter().map(String::as_str));
        assert_eq!(kept.len(), MAX_EXTS);
        assert!(kept.contains(&"x1023".to_string()));
        let over: Vec<String> = (0..=MAX_EXTS).map(name).collect();
        let got = distinct_extensions(over.iter().map(String::as_str));
        assert_eq!(got, kept, "the first 1,024, in file order");
        assert!(!got.contains(&"x1024".to_string()));
        // File order decides, not the extension's own order: with the files
        // reversed, the one left out is the other end's.
        let got = distinct_extensions(over.iter().rev().map(String::as_str));
        assert_eq!(got.len(), MAX_EXTS);
        assert!(got.contains(&"x1024".to_string()) && !got.contains(&"x0".to_string()));
    }

    fn paths(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    #[test]
    fn path_offsets_slice_the_joined_text() {
        let (p, t) = path_fields(
            "Show",
            &paths(&["Season 1", "E01.WEB-DL.mkv"]),
            &mut tokenizer::Budget::new(MAX_PATHS_WORK),
        );
        assert_eq!(p.text, "Season 1\nE01.WEB-DL.mkv");
        assert_eq!(t.text, "Show\nSeason 1\nE01.WEB-DL.mkv");
        for s in [&p, &t] {
            for t in &s.tokens {
                let slice = &s.text[t.offset_from..t.offset_to];
                assert!(
                    tokenizer::tokenize(slice).iter().any(|x| x.text == t.text),
                    "{t:?} from {slice:?}"
                );
            }
            assert!(s.tokens.iter().any(|t| t.text == "webdl"));
        }
    }

    /// The build [`path_fields`] replaced: each stream tokenized on its
    /// own, `text`'s entries a second time.
    fn tokenized_separately(paths: &[String]) -> PreTokenizedString {
        let mut text = String::new();
        let mut toks = Vec::new();
        let mut position = 0;
        for p in paths {
            if toks.len() >= MAX_PATH_TOKENS {
                break;
            }
            if !text.is_empty() {
                text.push('\n');
            }
            let start = text.len();
            text.push_str(p);
            let before = toks.len();
            let cap = MAX_PATH_TOKENS.min(before + MAX_NAME_TOKENS);
            position = tokenizer::tokenize_into(p, position, &mut toks, cap);
            for t in &mut toks[before..] {
                t.from += start;
                t.to += start;
            }
        }
        PreTokenizedString {
            text,
            tokens: toks.into_iter().map(tokenizer::to_tantivy).collect(),
        }
    }

    fn same_as_separately(name: &str, entries: &[String]) {
        let (p, t) = path_fields(name, entries, &mut tokenizer::Budget::new(MAX_PATHS_WORK));
        assert_eq!(p, tokenized_separately(entries));
        let all: Vec<String> = std::iter::once(name.to_owned())
            .chain(entries.iter().cloned())
            .collect();
        assert_eq!(t, tokenized_separately(&all));
    }

    /// Near and past the token caps: the name's tokens move where `text`
    /// stops, and an entry can be cut by either cap.
    #[test]
    fn path_and_text_tokens_are_unchanged_at_the_caps() {
        let word = |i: usize| format!("w{i}x a{i} ");
        let entry = |n: usize, k: usize| (0..n).map(|i| word(i * 7 + k)).collect::<String>();
        for name_words in [0, 1, 37, 200, 400] {
            let name = entry(name_words, 1);
            for per in [1, 100, 170, 171, 300] {
                let entries: Vec<String> = (0..80).map(|k| entry(per, k)).collect();
                same_as_separately(&name, &entries);
            }
        }
        same_as_separately("", &paths(&["", "a", "", "b c"]));
    }

    proptest::proptest! {
        #[test]
        fn path_and_text_tokens_are_unchanged(
            name in "[a-zA-Z0-9 ._\\-+日本ｶﾞ\u{301}]{0,40}",
            entries in proptest::collection::vec("[a-zA-Z0-9 ._\\-+/日本ｶﾞ\u{301}]{0,60}", 0..20),
        ) {
            same_as_separately(&name, &entries);
        }
    }

    /// A torrent's paths are tokenized within one budget, however many
    /// and however long: what's past it adds no tokens to either field.
    #[test]
    fn a_torrents_path_work_is_bounded() {
        // Every entry spends it.
        let mut entries: Vec<String> = (0..100)
            .map(|i| {
                if i % 2 == 0 {
                    "-.-/_".repeat(9)
                } else {
                    format!("{}{i}", "y".repeat(80))
                }
            })
            .collect();
        entries.push("last.entry".into());
        let (_, all) = path_fields(
            "name",
            &entries,
            &mut tokenizer::Budget::new(MAX_PATHS_WORK),
        );
        assert!(all.tokens.iter().any(|t| t.text == "last"));
        for budget in [0, 100, 1_000] {
            let mut b = tokenizer::Budget::new(budget);
            let (p, t) = path_fields("name", &entries, &mut b);
            assert!(b.is_spent(), "{budget}");
            for s in [&p, &t] {
                assert!(!s.tokens.iter().any(|t| t.text == "last"), "{budget}");
            }
        }
    }

    #[test]
    fn flags_map_to_names() {
        let names: Vec<_> = flag_names(flags::PRIVATE | flags::BACKFILL).collect();
        assert_eq!(names, ["private", "backfill"]);
    }

    #[test]
    fn titles_rank_by_confidence_then_canonical_then_language() {
        let a = |confidence, source| Identified {
            source: lodestar_store::SourceId::new(source).unwrap(),
            confidence,
            ids: Vec::new(),
            canonical_title: None,
            alt_titles: Vec::new(),
        };
        let (hi, lo) = (a(90, 5), a(80, 1));
        let mut ranks = [
            (title_rank(&lo, None, 0), "lo canonical"),
            (title_rank(&hi, Some("fr"), 3), "hi fr"),
            (title_rank(&hi, Some("und"), 2), "hi und"),
            (title_rank(&hi, Some("en-gb"), 4), "hi en-gb"),
            (title_rank(&hi, Some("en"), 1), "hi en"),
            (title_rank(&hi, None, 0), "hi canonical"),
            (title_rank(&hi, Some("de"), 5), "hi de"),
        ];
        ranks.sort();
        let order: Vec<&str> = ranks.iter().map(|r| r.1).collect();
        assert_eq!(
            order,
            [
                "hi canonical",
                "hi en",
                "hi en-gb",
                "hi und",
                "hi de",
                "hi fr",
                "lo canonical"
            ]
        );
    }
}

/// X-trigram-switch: `search.trigram` off builds documents without
/// `name_trigram` and refuses `/…/` searches; everything else answers as
/// with it on. A flip on an existing index rewrites nothing when turned
/// off, and backfills the grams when turned back on.
#[cfg(test)]
mod trigram_switch {
    use std::path::Path;
    use std::sync::Arc;

    use lodestar_store::{Store, StoreConfig};

    use super::*;
    use crate::population::Availability;
    use crate::{CancelToken, Error, Lease, Node, SearchIndex, Sort};

    const HEAP: usize = 15 << 20;
    const NOW: i64 = 1_800_000_000;

    /// Names with grams in common and apart, one past the prefix (its
    /// marker), and one too short for a gram.
    fn names() -> Vec<String> {
        let mut names: Vec<String> = [
            "Big.Buck.Bunny.2008.1080p.mkv",
            "Sintel.2010.720p.mkv",
            "Tears.of.Steel.2012.2160p.mkv",
            "Cosmos.Laundromat.2015.1080p.mkv",
            "Elephants.Dream.2006.720p.mkv",
            "ab",
        ]
        .map(str::to_owned)
        .to_vec();
        names.push(format!("{}.Spring.2019.1080p.mkv", "Open.Movie".repeat(12)));
        names
    }

    fn store(dir: &Path) -> Store {
        use lodestar_bencode::{OwnedValue, to_vec};
        let mut store = Store::open(dir.join("s.db"), StoreConfig::default()).unwrap();
        for name in names() {
            let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
            let raw = to_vec(&OwnedValue::Dict(
                [
                    ("length", OwnedValue::Int(1 << 20)),
                    ("name", b(&name)),
                    ("piece length", OwnedValue::Int(1 << 16)),
                    ("pieces", OwnedValue::Bytes(vec![0; 20])),
                ]
                .into_iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v))
                .collect(),
            ));
            let info = lodestar_metainfo::Info::parse(&raw).unwrap();
            store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1_700_000_000,
                    metadata_at: 1_700_000_001,
                    extra_flags: 0,
                    source: lodestar_store::SourceId::new(0).unwrap(),
                }])
                .unwrap();
        }
        store
    }

    /// The index at `dir`, built to `search.trigram` = `on` and caught up
    /// with `store` (a backfill included).
    fn index(dir: &Path, store: &mut Store, on: bool) -> SearchIndex {
        let index = SearchIndex::open(dir)
            .unwrap()
            .with_generations(trigram_generations(on))
            .unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        drop(w);
        index.refresh().unwrap();
        index
    }

    /// `name_trigram` terms in live documents' segments.
    fn grams(index: &SearchIndex) -> u64 {
        let field = index.fields().name_trigram;
        let (_, reader) = index.raw();
        reader
            .searcher()
            .segment_readers()
            .iter()
            .map(|s| s.inverted_index(field).unwrap().terms().num_terms() as u64)
            .sum()
    }

    fn q(text: &str) -> Node {
        crate::parse(text).unwrap()
    }

    /// Every hit of `text`, by id and score, and the total.
    fn hits(index: &SearchIndex, text: &str) -> (usize, Vec<(u64, f32)>) {
        let r = index
            .search_page(&index.query(&q(text), NOW), Sort::Relevance, 100, 0)
            .unwrap();
        (r.total, r.hits.iter().map(|h| (h.id, h.score)).collect())
    }

    fn lease(index: &Arc<SearchIndex>, text: &str) -> Result<Lease, Error> {
        Lease::new(
            index.clone(),
            &q(text),
            NOW,
            Sort::Relevance,
            &CancelToken::new(),
        )
    }

    const PLAIN: &[&str] = &[
        "",
        "1080p",
        "steel OR dream",
        "bunny -2008",
        "\"tears of steel\"",
        "size:>100KB",
        "open movie spring",
    ];

    /// A document's `path` and `text` tokens come within the torrent's
    /// paths budget: past about 8 MiB of ASCII paths, later entries add
    /// none.
    #[test]
    fn a_documents_paths_are_tokenized_within_its_budget() {
        use tantivy::schema::document::{ReferenceValue, ReferenceValueLeaf, Value};
        let (_, f) = crate::schema::build();
        let tmp = tempfile::tempdir().unwrap();
        let mut store = store(tmp.path());
        let row = store.torrent(1).unwrap().unwrap();
        let mut doc = TorrentDoc::new(&row, &store.files(1).unwrap().unwrap());
        let entry = "a".repeat(4096);
        let past = MAX_PATHS_WORK / (2 * entry.len()) + 10;
        doc.path_entries = vec![entry; past];
        doc.path_entries.push("last.entry".into());
        let d = doc.to_document(&f);
        for field in [f.path, f.text] {
            let toks = match d.get_first(field).map(|v| v.as_value()) {
                Some(ReferenceValue::Leaf(ReferenceValueLeaf::PreTokStr(p))) => p.tokens.clone(),
                other => panic!("{other:?}"),
            };
            assert!(!toks.iter().any(|t| t.text == "last"));
        }
        // Within it, the last entry counts.
        doc.path_entries.drain(..past - 10);
        let d = doc.to_document(&f);
        let Some(ReferenceValue::Leaf(ReferenceValueLeaf::PreTokStr(p))) =
            d.get_first(f.path).map(|v| v.as_value())
        else {
            panic!("no path field");
        };
        assert!(p.tokens.iter().any(|t| t.text == "last"));
    }

    #[test]
    fn a_document_has_grams_only_while_the_producer_is_on() {
        let (_, f) = crate::schema::build();
        let tmp = tempfile::tempdir().unwrap();
        let mut store = store(tmp.path());
        // The long name: its grams and the marker.
        let id = names().len() as i64;
        let row = store.torrent(id).unwrap().unwrap();
        let doc = TorrentDoc::new(&row, &store.files(id).unwrap().unwrap());
        let on = doc.to_document_for(&f, &trigram_generations(true));
        let off = doc.to_document_for(&f, &trigram_generations(false));
        // On is what `to_document` writes; this build ships it on.
        assert_eq!(on, doc.to_document(&f));
        assert_eq!(trigram_generations(true), Generations::current());
        assert!(on.get_first(f.name_trigram).is_some());
        assert!(off.get_first(f.name_trigram).is_none());
        // Every other value is the same, in the same order.
        let mut rest = TantivyDocument::new();
        for (field, v) in on.field_values() {
            if field != f.name_trigram {
                rest.add_field_value(field, v);
            }
        }
        assert_eq!(rest, off);
    }

    #[test]
    fn off_builds_no_grams_and_refuses_regex_with_its_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = store(tmp.path());
        let on = Arc::new(index(&tmp.path().join("on"), &mut s, true));
        let off = Arc::new(index(&tmp.path().join("off"), &mut s, false));
        assert_eq!(on.num_docs(), names().len() as u64);
        assert_eq!(off.num_docs(), on.num_docs());
        // Default on is as RX-1 shipped it: grams, the marker, regex.
        assert!(!on.regex_off());
        assert_eq!(on.availability("name_trigram"), Availability::Ready);
        assert!(grams(&on) > 0);
        let found = lease(&on, "/(bunny|steel)/").unwrap();
        assert_eq!(found.total().value, 2);
        // Off: not one gram, and every way a search compiles refuses it.
        assert!(off.regex_off());
        assert_eq!(off.availability("name_trigram"), Availability::NoProducer);
        assert_eq!(grams(&off), 0);
        assert!(matches!(
            lease(&off, "/(bunny|steel)/"),
            Err(Error::RegexOff)
        ));
        assert!(matches!(
            lease(&off, "1080p (/bun+y/ OR dream)"),
            Err(Error::RegexOff)
        ));
        let cancel = CancelToken::new();
        assert!(matches!(
            off.compile_cancelled(&q("/steel/"), NOW, 0, false, &cancel),
            Err(Error::RegexOff)
        ));
        assert_eq!(
            Error::RegexOff.to_string(),
            "regex search is off on this server: its trigram index isn't built \
             (search.trigram is off)"
        );
        assert_eq!(
            format!("{:?}", crate::log_events::error(&Error::RegexOff)),
            format!("{:?}", lodestar_log::Error::kind("regex_off"))
        );
        // Searches without a pattern answer exactly as with it on: the
        // same torrents, order and scores.
        for text in PLAIN {
            assert_eq!(hits(&off, text), hits(&on, text), "{text:?}");
            let (a, b) = (lease(&off, text).unwrap(), lease(&on, text).unwrap());
            assert_eq!(a.total(), b.total(), "{text:?}");
        }
    }

    #[test]
    fn a_flip_off_rewrites_nothing_and_a_flip_on_backfills() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = store(tmp.path());
        let dir = tmp.path().join("v");
        let n = names().len() as u64;
        let before = grams(&index(&dir, &mut s, true));
        assert!(before > 0);
        // Off on an index built with grams: nothing to walk, the grams
        // already written stay unread, and regex is refused at once.
        let off = SearchIndex::open(&dir)
            .unwrap()
            .with_generations(trigram_generations(false))
            .unwrap();
        assert_eq!(off.availability("name_trigram"), Availability::NoProducer);
        let mut w = off.writer(HEAP).unwrap();
        let c = w.catch_up_counted(&mut s, 100).unwrap();
        assert_eq!(c.backfilled, 0, "turning it off rewrites nothing");
        w.commit().unwrap();
        drop(w);
        off.refresh().unwrap();
        assert_eq!(grams(&off), before);
        let off = Arc::new(off);
        assert!(matches!(lease(&off, "/steel/"), Err(Error::RegexOff)));
        drop(off);
        // Back on: the recorded generation 0 differs from this build's,
        // so every torrent is walked again, and regex is answered.
        let on = SearchIndex::open(&dir)
            .unwrap()
            .with_generations(trigram_generations(true))
            .unwrap();
        assert_eq!(
            on.availability("name_trigram"),
            Availability::Backfilling {
                done: 0,
                upto: n as i64
            }
        );
        // While it backfills, a pattern verifies every name: answered.
        let on = Arc::new(on);
        assert_eq!(lease(&on, "/steel/").unwrap().total().value, 1);
        let mut w = on.writer(HEAP).unwrap();
        let c = w.catch_up_counted(&mut s, 100).unwrap();
        assert_eq!(c.backfilled, n as usize);
        w.commit().unwrap();
        drop(w);
        on.refresh().unwrap();
        assert_eq!(on.availability("name_trigram"), Availability::Ready);
        assert_eq!(on.num_docs(), n, "replaced, not duplicated");
        assert_eq!(lease(&on, "/steel/").unwrap().total().value, 1);
        // A fresh index built off, then turned on, ends with exactly the
        // grams one built on has.
        let fresh = tmp.path().join("fresh");
        let built_off = index(&fresh, &mut s, false);
        assert_eq!(grams(&built_off), 0);
        drop(built_off);
        let turned_on = index(&fresh, &mut s, true);
        assert_eq!(turned_on.availability("name_trigram"), Availability::Ready);
        assert_eq!(
            grams(&turned_on),
            grams(&index(&tmp.path().join("ref"), &mut s, true))
        );
    }

    #[test]
    fn an_alert_with_a_pattern_waits_while_off() {
        use crate::{Due, PercolateLimits, percolate};
        let tmp = tempfile::tempdir().unwrap();
        let mut s = store(tmp.path());
        let limits = PercolateLimits {
            keep: 100,
            max_range: 1_000,
        };
        let (pattern, plain) = (q("/steel/"), q("steel"));
        let due = |query| Due {
            id: 0,
            watermark: 0,
            query,
            utc_offset: 0,
            count_only: false,
            stems: false,
            stoppable: false,
            hold_unresolved: false,
        };
        let run = |index: &SearchIndex| {
            let dues = [
                Due {
                    id: 1,
                    ..due(&pattern)
                },
                Due {
                    id: 2,
                    ..due(&plain)
                },
            ];
            percolate(index, &dues, i64::MAX, limits, NOW, &CancelToken::new()).unwrap()
        };
        let matched = |p: &crate::Percolation| -> Vec<(i64, Vec<i64>)> {
            p.matched
                .iter()
                .map(|m| (m.id, m.torrent_ids.clone()))
                .collect()
        };
        // On: both match Tears of Steel (id 3).
        let on = run(&index(&tmp.path().join("on"), &mut s, true));
        assert_eq!(matched(&on), [(1, vec![3]), (2, vec![3])]);
        // Off: the pattern isn't run (its watermark stays, so it catches
        // up once turned back on); it's not a failure either.
        let off_index = index(&tmp.path().join("off"), &mut s, false);
        let off = run(&off_index);
        assert_eq!(matched(&off), [(2, vec![3])]);
        assert!(off.failed.is_empty() && !off.stopped);
        // A one-torrent pass (a promoted torrent's) runs the pattern on
        // that one name, whatever the watermarks given: second, so it
        // compiles through the stoppable path too.
        for (plain_first, id) in [(true, 3), (false, 3), (true, 2)] {
            let (a, b) = (
                Due {
                    id: 1,
                    ..due(&pattern)
                },
                Due {
                    id: 2,
                    ..due(&plain)
                },
            );
            let dues = if plain_first { [b, a] } else { [a, b] };
            let one =
                crate::percolate_one(&off_index, &dues, id, NOW, &CancelToken::new()).unwrap();
            assert!(one.failed.is_empty() && !one.stopped);
            let hit = if id == 3 { vec![3] } else { vec![] };
            let mut got = matched(&one);
            got.sort();
            assert_eq!(got, [(1, hit.clone()), (2, hit)], "{plain_first} {id}");
        }
    }
}
