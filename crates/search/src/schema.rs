//! The torrent index schema (architecture §8). The trigram field arrives
//! with regex search, the swarm fields with M4.
//!
//! v5 (B6, facets): `release_year`, the year histogram's fast column.
//!
//! v6 (SB-6, M7's one bump): `verified`, `source` and `network` (SRC-3,
//! §18.6), `payload_sig`, `group_key` and `group_minhash` (grouping,
//! §6), `name_trigram` (the regex prefilter, §8), and in the file index
//! `category`, `pieces_root` and `size_bucket`. Fields
//! whose producers haven't shipped are defined and left empty; their
//! population is tracked per field ([`crate::population`]).
//!
//! v7 (X-search-files-5, a second M7 bump the runner allowed before the
//! v0.5.2 cut): `file_bucket` and `file_ext_bucket`, the size buckets of
//! a torrent's covered files, alone and with each file's extension, so
//! `file:(size:…)` and `file:(ext:… size:…)` read torrent postings for
//! the buckets wholly inside the range and the file index only at its
//! edges; and `title_identity` (B13's key, for B13b). The rebuild fills
//! them; their population is tracked too.
//!
//! v8 (GS-2b): `group_key` becomes a fast column only, no longer indexed.
//! Indexed, it would copy `title_identity`'s whole term dictionary (~30 B
//! per torrent, GS-2 decisions); collapse-by-group (GS-3) needs only each
//! document's value, and finds a group's members by `title_identity`'s
//! term, which holds the same value. A field's options can't change in
//! place, so this is a version bump and a rebuild.
//!
//! v9 (X-sig-variants-index): `payload_sig_flags`, the payload signature
//! the padding flags alone give
//! ([`lodestar_classify::payload::payload_sig_by_flags`]), indexed only
//! and written only where it differs from `payload_sig`, so `sig:` finds
//! a torrent by either variant. The rebuild fills it.
//!
//! v10 (X-index-bytes): the same documents in fewer bytes, nothing a
//! search returns changes. `id` is no longer stored (ids come from its
//! fast column) and, like `payload_sig`, has no fieldnorms; the
//! docstore is zstd (v11 went back to LZ4); and the signature, title-identity and
//! MinHash keys are indexed as 32-bit terms ([`narrow`]). `payload_sig`
//! becomes a fast column only, and `payload_sig_key` holds its 32-bit
//! term. A match on a 32-bit term is checked against the 64-bit column
//! (`payload_sig`, or `group_key` for `title_identity`; [`crate::key`]),
//! so a collision of the narrow terms can't make a false match; MinHash
//! band terms are candidates the caller confirms on the stored sizes.
//! `hash` is gone: the store resolves info hashes ([`crate::hashes`]).
//! `filter_size` and `filter_files` are the filter's size and file count
//! where they differ from `size` and `files`, and the file index holds every file that doesn't count as padding
//! ([`crate::files`]).
//!
//! v11 (X-regex-verify-speed): the docstore is LZ4 again ([`settings`]):
//! it holds only the names, and only a `/…/` search's verify reads it for
//! many torrents at once, which zstd made about three times as slow. No
//! field changes, so v10 still serves every search while v11 is built.
//!
//! Only `name` is stored; everything shown comes from SQLite.

use lodestar_classify::Category;
use tantivy::IndexSettings;
use tantivy::schema::{
    Field, IndexRecordOption, NumericOptions, Schema, TextFieldIndexing, TextOptions,
};
use tantivy::store::Compressor;

use crate::tokenizer::NAME_TOKENIZER;

/// The tokenizer of `name_trigram`: the lowercased name's overlapping
/// three-character grams (§8: the zoekt technique). Registered on every
/// index, so a writer can open an index that has the field.
pub const TRIGRAM_TOKENIZER: &str = "trigram";

/// The trigram analyzer [`TRIGRAM_TOKENIZER`] names.
pub fn trigram_analyzer() -> tantivy::tokenizer::TextAnalyzer {
    use tantivy::tokenizer::{LowerCaser, NgramTokenizer, TextAnalyzer};
    let grams = NgramTokenizer::all_ngrams(3, 3).expect("3..=3 is a valid gram range");
    TextAnalyzer::builder(grams).filter(LowerCaser).build()
}

/// Bump on any schema change: a new version is a new index directory,
/// built in the background while the old one serves (§8).
pub const SCHEMA_VERSION: u32 = 11;
/// Bump on any tokenizer change, for the same reason. 2: names are
/// composed before tokenizing (SEARCH-04).
pub const TOKENIZER_VERSION: u32 = 2;

/// Field boosts for phase-1 ranking (§8).
pub const NAME_BOOST: f32 = 3.0;
pub const PATH_BOOST: f32 = 1.0;
/// Added for a word in the effective title, on top of the name boost: a
/// torrent whose files say it's the thing outranks one that only
/// mentions it in a path (§8).
pub const TITLE_BOOST: f32 = 2.0;
/// The phase-1 score of a word matched only by its stem in the title
/// (§8's "plurals and suffixes" tier): a constant, well under a typical
/// exact match's BM25, so exact matches rank first.
pub const STEM_SCORE: f32 = 0.25;

/// The torrent index's settings (v11): its docstore holds only the names,
/// in LZ4 over 16 KiB blocks. Regex verify reads up to every name in it
/// within a search ([`crate::regex_verify`]), so it's stored to be read
/// fast: zstd (v10) took 7.8 B a torrent less and about three times as
/// long to read. A block is a few hundred names: a lone one still costs
/// one small read (facet labels). Written into the index's `meta.json`,
/// and each store file names its own compressor, so an older index reads
/// and grows as it was created.
pub fn settings() -> IndexSettings {
    IndexSettings {
        docstore_compression: Compressor::Lz4,
        docstore_blocksize: 16_384,
        ..IndexSettings::default()
    }
}

/// The 32-bit index term of a 64-bit key (v10): its two halves xored,
/// so both halves' bits count. Two keys can share a term; every match on
/// one is checked against the full key ([`crate::key`]).
pub const fn narrow(key: u64) -> u64 {
    (key ^ (key >> 32)) & 0xffff_ffff
}

#[derive(Debug, Clone, Copy)]
pub struct Fields {
    pub id: Field,
    /// Every 20-byte swarm hash (v1, truncated v2), before v10 only: this
    /// build's schema has no such field ([`ABSENT`](crate::compile::ABSENT)),
    /// and `hash:` is resolved by the store ([`crate::hashes`]). An older
    /// index serving during the rebuild answers from it.
    pub hash: Field,
    pub name: Field,
    /// Each distinct directory name once, then every file name. Words
    /// only, no positions: phrase and NEAR within one file name are the
    /// file index's job (M3), and positions here would cost more than the
    /// whole budget allows (§3, §16).
    pub path: Field,
    /// The name and the path entries together, words only. An unfielded
    /// word matches here, one posting list instead of a name-or-path
    /// union per word, which halves the cost of broad multi-word queries
    /// (§16); `name` adds its boost on top.
    pub text: Field,
    /// Lowercased file extensions (keyword).
    pub ext: Field,
    /// Flag names (keyword): private, v2, hybrid, …
    pub flag: Field,
    pub size: Field,
    /// v10. The filter's size, where it isn't `size`: the sizes of the
    /// files that don't count as padding
    /// ([`lodestar_classify::payload::honoured_padding`]), added up. A fast
    /// column only, absent on most documents, which then read `size`. Only
    /// a filter rule's own search reads it ([`SearchIndex::query_rule`]).
    ///
    /// [`SearchIndex::query_rule`]: crate::SearchIndex::query_rule
    pub filter_size: Field,
    pub files: Field,
    /// v10. The filter's file count, where it isn't `files`: how many of
    /// the listed files don't count as padding, a partial list's included.
    /// As [`filter_size`](Self::filter_size) otherwise.
    pub filter_files: Field,
    pub largest: Field,
    pub piece_len: Field,
    pub discovered: Field,
    pub metadata: Field,
    /// The effective title and each alternative title (§6), with
    /// positions for `title:"…"`.
    pub title: Field,
    /// Light stems ([`crate::stem`]) of the title words, each once,
    /// words only. A query word matches here as an alternative to its
    /// exact form.
    pub title_stem: Field,
    /// Keyword facets as `key:value` (`res:2160p`, `type:movie`,
    /// `has:nfo`); see [`TagKey`](crate::query::TagKey).
    pub tag: Field,
    /// Every year, season and episode the release names (a pack or a
    /// range gives several), in the inverted index.
    pub year: Field,
    pub season: Field,
    pub episode: Field,
    /// The release's first (lowest) year, one value per torrent in a
    /// fast column, for the year histogram (B6). `year` holds every
    /// year of a span and has no column.
    pub release_year: Field,
    pub junk: Field,
    /// Per-category share of the files and of the bytes, 0–100, in
    /// [`Category::ALL`] order. Only non-zero shares are written.
    pub cat_count: [Field; 10],
    pub cat_bytes: [Field; 10],
    /// v6. Whether the item has verified metadata (`yes`/`no`, keyword):
    /// SRC-3 fills it and hides `no` unless asked for (§18.6).
    pub verified: Field,
    /// v6. The sources that found it (keyword, several), for `source:`.
    pub source: Field,
    /// v6. Its network tier (`bt`, `bt-i2p`, …; keyword), for `network:`.
    pub network: Field,
    /// v6. The exact payload signature (§6: a hash of the sorted
    /// non-padding file sizes), fast for the "Identical clones" panel
    /// and to check `payload_sig_key`'s matches. Indexed too before v10,
    /// where it was its own term (see [`Fields::narrow_keys`]).
    pub payload_sig: Field,
    /// v10. `payload_sig`'s 32-bit term ([`narrow`]), indexed only, for
    /// `sig:`; each match is checked against `payload_sig`'s column.
    pub payload_sig_key: Field,
    /// v9. The payload signature the padding flags alone give, where it
    /// differs from `payload_sig` (a file flagged as padding that isn't
    /// honoured as padding): in the inverted index only, for `sig:`.
    /// Absent on most documents.
    pub payload_sig_flags: Field,
    /// v6. The grouping key: [`doc::title_identity`](crate::doc::title_identity),
    /// the same value as `title_identity`'s term (plan Q8). A fast column
    /// only since v8 (GS-2b), for collapse-by-group's "+N others".
    pub group_key: Field,
    /// v6. The MinHash bands over the major file sizes (several), in the
    /// inverted index, for near-duplicate candidates.
    pub group_minhash: Field,
    /// v6. The name's trigrams, docs only (no freqs, positions or norms),
    /// for substring search and the regex prefilter. Off in low-resource
    /// mode (§3).
    pub name_trigram: Field,
    /// v7. The distinct [`size_code`](crate::files::size_code)s (a size
    /// bucket split at its floor) of the files the file index covers
    /// ([`crate::files::covered_buckets`]), in the inverted index only. A
    /// file has exactly one code, so a code wholly inside a
    /// `file:(size:…)` range answers for every file in it.
    pub file_bucket: Field,
    /// v7. The same files' `{ext}:{code}` pairs (keyword, docs only),
    /// for `file:(ext:… size:…)`: one file's extension and bucket
    /// together, so it's exact for one file.
    pub file_ext_bucket: Field,
    /// v7. [`doc::title_identity`](crate::doc::title_identity), indexed
    /// only: "other versions of this" as one term (B13b reads it). A
    /// 32-bit term since v10, each match checked against `group_key`.
    pub title_identity: Field,
    /// Whether the key fields hold 32-bit terms ([`narrow`]): v10 and
    /// later, where `payload_sig_key` exists. An older index serving
    /// during the rebuild holds full 64-bit terms in `payload_sig`,
    /// `title_identity` and `group_minhash`, and is read that way.
    pub narrow_keys: bool,
}

impl Fields {
    /// The term a key field holds for `key`: [`narrow`]ed where
    /// [`Fields::narrow_keys`], else the key itself.
    pub fn key_term(&self, key: u64) -> u64 {
        if self.narrow_keys { narrow(key) } else { key }
    }

    /// The indexed field whose terms find a torrent's own payload
    /// signature: `payload_sig_key` (v10), or `payload_sig` itself on an
    /// older index.
    pub fn sig_terms(&self) -> Field {
        if self.narrow_keys {
            self.payload_sig_key
        } else {
            self.payload_sig
        }
    }
}

/// The fields v6 added to the torrent index, by name: the ones whose
/// population is tracked ([`crate::population`]). Every older field is
/// filled for every document by construction.
pub const V6_FIELDS: [&str; 7] = [
    "verified",
    "source",
    "network",
    "payload_sig",
    "group_key",
    "group_minhash",
    "name_trigram",
];

/// The fields v7 added to the torrent index, by name, tracked as
/// [`V6_FIELDS`] are.
pub const V7_FIELDS: [&str; 3] = ["file_bucket", "file_ext_bucket", "title_identity"];

/// The field v9 added to the torrent index, tracked as [`V6_FIELDS`] are.
pub const V9_FIELDS: [&str; 1] = ["payload_sig_flags"];

/// The fields v10 added to the torrent index. Not tracked on their own,
/// nor reported missing on an older index: `payload_sig_key` is written
/// with `payload_sig`, whose population stands for both, and a document
/// without `filter_size` or `filter_files` reads `size` or `files`.
pub const V10_FIELDS: [&str; 3] = ["payload_sig_key", "filter_size", "filter_files"];

/// The fast-field name of a category share.
pub fn share_field(bytes: bool, cat: Category) -> String {
    format!(
        "cat_{}_{}",
        if bytes { "bytes" } else { "count" },
        cat.as_str()
    )
}

pub fn build() -> (Schema, Fields) {
    let mut b = Schema::builder();
    let text = |stored: bool, positions: bool| {
        let opts = TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(NAME_TOKENIZER)
                .set_index_option(if positions {
                    IndexRecordOption::WithFreqsAndPositions
                } else {
                    IndexRecordOption::WithFreqs
                }),
        );
        if stored { opts.set_stored() } else { opts }
    };
    let keyword = TextOptions::default()
        .set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer("raw")
                .set_index_option(IndexRecordOption::Basic)
                .set_fieldnorms(false),
        )
        .set_fast("raw");
    // Range filters run on fast fields; an inverted index would only add
    // bytes (§3).
    let num = || NumericOptions::default().set_fast();
    let multi = || NumericOptions::default().set_indexed();
    let mut shares =
        |bytes: bool| Category::ALL.map(|c| b.add_u64_field(&share_field(bytes, c), num()));
    let cat_count = shares(false);
    let cat_bytes = shares(true);
    let fields = Fields {
        // v10: not stored (ids come from the column) and no fieldnorms
        // (`INDEXED` adds them; a numeric field is never BM25-scored).
        id: b.add_u64_field("id", NumericOptions::default().set_indexed().set_fast()),
        // v10: not in the index.
        hash: crate::compile::ABSENT,
        name: b.add_text_field("name", text(true, true)),
        path: b.add_text_field("path", text(false, false)),
        text: b.add_text_field("text", text(false, false)),
        ext: b.add_text_field("ext", keyword.clone()),
        flag: b.add_text_field("flag", keyword.clone()),
        size: b.add_u64_field("size", num()),
        filter_size: b.add_u64_field("filter_size", num()),
        files: b.add_u64_field("files", num()),
        filter_files: b.add_u64_field("filter_files", num()),
        largest: b.add_u64_field("largest", num()),
        piece_len: b.add_u64_field("piece_len", num()),
        discovered: b.add_i64_field("discovered", num()),
        metadata: b.add_i64_field("metadata", num()),
        title: b.add_text_field("title", text(false, true)),
        title_stem: b.add_text_field(
            "title_stem",
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("whitespace")
                    .set_index_option(IndexRecordOption::Basic)
                    .set_fieldnorms(false),
            ),
        ),
        tag: b.add_text_field("tag", keyword.clone()),
        year: b.add_u64_field("year", multi()),
        season: b.add_u64_field("season", multi()),
        episode: b.add_u64_field("episode", multi()),
        release_year: b.add_u64_field("release_year", num()),
        junk: b.add_u64_field("junk", num()),
        cat_count,
        cat_bytes,
        verified: b.add_text_field("verified", keyword.clone()),
        source: b.add_text_field("source", keyword.clone()),
        network: b.add_text_field("network", keyword.clone()),
        // v10: a column only; its 32-bit term is `payload_sig_key`.
        payload_sig: b.add_u64_field("payload_sig", num()),
        payload_sig_key: b.add_u64_field("payload_sig_key", multi()),
        payload_sig_flags: b.add_u64_field("payload_sig_flags", multi()),
        group_key: b.add_u64_field("group_key", num()),
        group_minhash: b.add_u64_field("group_minhash", multi()),
        name_trigram: b.add_text_field(
            "name_trigram",
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(TRIGRAM_TOKENIZER)
                    .set_index_option(IndexRecordOption::Basic)
                    .set_fieldnorms(false),
            ),
        ),
        file_bucket: b.add_u64_field("file_bucket", multi()),
        title_identity: b.add_u64_field("title_identity", multi()),
        file_ext_bucket: b.add_text_field(
            "file_ext_bucket",
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("raw")
                    .set_index_option(IndexRecordOption::Basic)
                    .set_fieldnorms(false),
            ),
        ),
        narrow_keys: true,
    };
    (b.build(), fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v6_fields_exist_with_their_names() {
        let (schema, f) = build();
        for name in V6_FIELDS
            .iter()
            .chain(&V7_FIELDS)
            .chain(&V9_FIELDS)
            .chain(&V10_FIELDS)
        {
            assert!(schema.get_field(name).is_ok(), "{name}");
        }
        // v9: in the inverted index only, never a column.
        let flags = schema.get_field_entry(f.payload_sig_flags);
        assert!(flags.is_indexed() && !flags.is_fast() && !flags.is_stored());
        assert_eq!(
            schema.get_field_name(f.payload_sig_flags),
            "payload_sig_flags"
        );
        let named = [
            (f.verified, "verified"),
            (f.source, "source"),
            (f.network, "network"),
            (f.payload_sig, "payload_sig"),
            (f.group_key, "group_key"),
            (f.group_minhash, "group_minhash"),
            (f.name_trigram, "name_trigram"),
        ];
        for (field, name) in named {
            assert_eq!(schema.get_field_name(field), name);
        }
        // v10: a column only; its 32-bit term is `payload_sig_key`.
        let sig = schema.get_field_entry(f.payload_sig);
        assert!(!sig.is_indexed() && sig.is_fast());
        let sig_key = schema.get_field_entry(f.payload_sig_key);
        assert!(sig_key.is_indexed() && !sig_key.is_fast() && !sig_key.has_fieldnorms());
        assert_eq!(schema.get_field_name(f.payload_sig_key), "payload_sig_key");
        assert!(f.narrow_keys);
        assert_eq!(f.sig_terms(), f.payload_sig_key);
        // v8: a column only; its members are found by `title_identity`.
        let key = schema.get_field_entry(f.group_key);
        assert!(key.is_fast() && !key.is_indexed());
    }

    /// v10 (X-index-bytes, options a and b): only `name` is stored, and
    /// `id` has no fieldnorms; nor does any numeric field.
    #[test]
    fn only_the_name_is_stored_and_numbers_have_no_norms() {
        let (schema, f) = build();
        let stored: Vec<&str> = schema
            .fields()
            .filter(|(_, e)| e.is_stored())
            .map(|(_, e)| e.name())
            .collect();
        assert_eq!(stored, ["name"]);
        let id = schema.get_field_entry(f.id);
        assert!(id.is_indexed() && id.is_fast() && !id.has_fieldnorms());
        for (_, e) in schema.fields() {
            if e.field_type().value_type() == tantivy::schema::Type::U64 {
                assert!(!e.has_fieldnorms(), "{}", e.name());
            }
        }
    }

    /// v11: the docstore is LZ4 over 16 KiB blocks, whatever Tantivy's
    /// defaults become.
    #[test]
    fn the_docstore_is_lz4() {
        let s = settings();
        assert_eq!(s.docstore_compression, Compressor::Lz4);
        assert_eq!(s.docstore_blocksize, 16_384);
    }

    /// v10 (option e): a key's term is 32 bits wide and folds both
    /// halves in.
    #[test]
    fn narrowing_keeps_32_bits_of_both_halves() {
        assert_eq!(narrow(0), 0);
        assert_eq!(narrow(0xffff_ffff), 0xffff_ffff);
        assert_eq!(narrow(1 << 32), 1);
        assert_eq!(narrow(u64::MAX), 0);
        assert_eq!(narrow(0x0123_4567_89ab_cdef), 0x0123_4567 ^ 0x89ab_cdef);
        let (_, f) = build();
        assert_eq!(f.key_term(1 << 40), 1 << 8);
        let wide = Fields {
            narrow_keys: false,
            ..f
        };
        assert_eq!(wide.key_term(1 << 40), 1 << 40);
        assert_eq!(wide.sig_terms(), f.payload_sig);
    }

    #[test]
    fn the_trigram_analyzer_lowercases_and_splits_in_threes() {
        let mut a = trigram_analyzer();
        let mut stream = a.token_stream("AbcD");
        let mut grams = Vec::new();
        while let Some(t) = stream.next() {
            grams.push(t.text.clone());
        }
        assert_eq!(grams, ["abc", "bcd"]);
    }
}
