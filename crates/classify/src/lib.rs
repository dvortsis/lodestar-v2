//! Classification (architecture §6 "Derived" and "Classification", §14
//! M3): what a torrent is made of and what it is.
//!
//! [`classify`] takes the torrent name and its file list and returns:
//! - the [`Composition`]: per-category counts and bytes, from the
//!   extension registry ([`ext`]);
//! - [`Structure`] fingerprints: disc layouts, rips, scene sets, repacks;
//! - the [`Effective`] title: the release parse of the name, or, for an
//!   uninformative name, of the dominant files or top folder;
//! - the [`ContentType`] with a confidence, and for adult content its
//!   [`AdultKind`] (§20.9);
//! - the [`Junk`] score with its reasons.
//!
//! [`classify_enriched`] also takes an adult-enrichment match
//! ([`EnrichmentMatch`]) as a strong adult signal; without one it's
//! [`classify_corrected`] exactly.
//!
//! It's pure and CPU-only, so it runs on the worker side of the prepare
//! step (§19.4). The cost is one pass over the files plus at most a few
//! release parses, whatever the file count.

mod adult;
mod composition;
mod content;
mod effective;
pub mod ext;
pub mod group;
mod junk;
pub mod payload;
mod record;
mod structure;

use std::collections::HashSet;

pub use adult::{
    ADULT_THRESHOLD, AdultKind, EnrichmentMatch, MATCH_CONFIDENCE, MatchKind, counters_lowered,
};
pub use composition::{COMP_VERSION, CategoryStat, Composition, DecodeError};
pub use content::ContentType;
pub use effective::{Effective, MAX_PLUGIN_CONFIDENCE, PluginTitle, ResolvedVia, via_plugin};
pub use ext::Category;
pub use junk::{ClaimedFile, Junk, JunkReason, claim_mismatch, lure_hits};
/// The crack check MW-6 and UC-2 read (owner §2.39).
pub mod crack {
    pub use crate::junk::{CRACK_WORDS, crack_words_in, cracked, words};
}
pub use record::{ENRICHMENT_VERSION, Record, RecordError};
pub use structure::Structure;

/// Bumped whenever a change alters any classification, so stored
/// results can be re-derived (§6 "Re-derivation without the raw dict").
/// 5: X-filter12-fix part 2.
pub const CLASSIFY_VERSION: u32 = 5;

/// One file of a torrent, with its path decoded to text. A single-file
/// torrent is one entry whose path is the torrent name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    /// Path segments below the torrent's root. Never empty.
    pub path: Vec<String>,
    pub size: u64,
    /// A padding file: not content. Set only where the torrent flags it
    /// and it looks like padding ([`payload::honoured_padding`]).
    pub padding: bool,
    /// The torrent flags it as padding (BEP 47's attribute, or a padding
    /// file's usual name), whether or not it counts as padding.
    pub claims_padding: bool,
}

impl FileInfo {
    pub fn new(path: Vec<String>, size: u64) -> FileInfo {
        FileInfo {
            path,
            size,
            padding: false,
            claims_padding: false,
        }
    }

    /// The file name: the last path segment (empty for an empty path).
    pub fn name(&self) -> &str {
        self.path.last().map_or("", String::as_str)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
    pub composition: Composition,
    pub structure: Structure,
    pub title: Effective,
    pub content_type: ContentType,
    /// 0–100: how sure the content type is.
    pub confidence: u8,
    /// Set exactly when the content type is [`ContentType::Adult`].
    pub adult_kind: Option<AdultKind>,
    pub junk: Junk,
    /// Index of the largest non-padding file.
    pub largest: Option<usize>,
    /// Folder levels below the root (0 for a flat torrent).
    pub depth: u16,
    pub distinct_extensions: u16,
}

impl Classification {
    /// This classification relabelled adult, as an Is adult correction
    /// makes it ([`classify_corrected`]): detection's adult kind if it found
    /// one, else the nearest kind for the content type.
    pub fn as_adult(&self) -> Classification {
        let mut c = self.clone();
        if c.adult_kind.is_none() {
            c.adult_kind = Some(adult::forced_kind(c.content_type));
            c.confidence = 100;
        }
        c.content_type = ContentType::Adult;
        c
    }
}

/// A correction you made to one torrent's classification (§20.7, §20.9).
/// It's kept with the torrent and applied every time it's classified
/// again, so a newer parser doesn't undo it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Correction {
    /// `Some(true)`: Is adult. `Some(false)`: Not adult.
    pub adult: Option<bool>,
    /// Not junk: no junk score and no reasons.
    pub not_junk: bool,
}

/// The file list of a parsed info dict, paths decoded with `encoding`.
/// `piece_len` is the torrent's piece length, which decides which flagged
/// files count as padding ([`payload::honoured_padding`]).
pub fn file_infos(
    files: &[lodestar_metainfo::File],
    encoding: lodestar_metainfo::TextEncoding,
    piece_len: u64,
) -> Vec<FileInfo> {
    let padding = payload::honoured_padding(files, piece_len);
    files
        .iter()
        .zip(padding)
        .map(|(f, padding)| FileInfo {
            path: f
                .path
                .iter()
                .map(|seg| {
                    lodestar_metainfo::Text {
                        raw: seg.clone(),
                        encoding,
                    }
                    .decode()
                    .into_owned()
                })
                .collect(),
            size: f.size,
            padding,
            claims_padding: f.is_padding(),
        })
        .collect()
}

/// What classification reads from the file list in one pass: the
/// composition, the largest non-padding file (the first of equal ones),
/// the folder depth and the extensions. Shared with
/// [`counters_lowered`], so both read the same largest file.
pub(crate) struct FileScan {
    pub(crate) composition: Composition,
    pub(crate) largest: Option<usize>,
    pub(crate) depth: usize,
    pub(crate) extensions: HashSet<ext::Ext>,
}

pub(crate) fn scan_files(files: &[FileInfo]) -> FileScan {
    let mut composition = Composition::default();
    let mut largest: Option<usize> = None;
    let mut depth = 0usize;
    let mut extensions: HashSet<ext::Ext> = HashSet::new();
    for (i, f) in files.iter().enumerate() {
        if f.padding {
            composition.add_padding(f.size);
            continue;
        }
        let e = ext::extension(f.name());
        composition.add(
            e.as_ref()
                .map_or(Category::Other, |e| ext::category_of(e.as_str())),
            f.size,
        );
        if let Some(e) = e {
            extensions.insert(e);
        }
        if largest.is_none_or(|l| f.size > files[l].size) {
            largest = Some(i);
        }
        depth = depth.max(f.path.len().saturating_sub(1));
    }
    FileScan {
        composition,
        largest,
        depth,
        extensions,
    }
}

pub fn classify(name: &str, files: &[FileInfo]) -> Classification {
    classify_corrected(name, files, Correction::default())
}

/// [`classify`], with your correction applied.
pub fn classify_corrected(name: &str, files: &[FileInfo], fix: Correction) -> Classification {
    classify_enriched(name, files, fix, None)
}

/// [`classify_corrected`], with an adult-enrichment match as a strong
/// adult signal (§20.9, plan Q13). With no match it gives exactly what
/// [`classify_corrected`] gives, so stored results stay valid and
/// [`CLASSIFY_VERSION`] doesn't change.
///
/// A match makes the torrent adult at [`MATCH_CONFIDENCE`], with the
/// reported kind where its own kind is video (Scene, Movie or VR); a
/// non-video kind is kept. Your
/// correction or classification rule (`fix`) still wins: Not adult skips
/// adult detection, match included, and Is adult gives the matched kind
/// at the correction's confidence, 100. A match only adds: without a Not adult fix
/// the result is adult, no less surely than without the match, and every
/// field other than the type, confidence and kind is unchanged.
///
/// **Filtering never judges this result alone (§20.7).** Pack and user
/// rules key on the content type (MW-3 fires only for Movie, TV or
/// Video), so relabelling an item Adult can drop a hold. The engine
/// judges detection's own, unmatched result ([`classify`], or this with
/// `Correction::default()` and no match); when a match makes adult an
/// item detection didn't call adult, the caller also judges the adult
/// reading and keeps the stricter verdict, as an Is adult rule does.
pub fn classify_enriched(
    name: &str,
    files: &[FileInfo],
    fix: Correction,
    enrichment: Option<EnrichmentMatch>,
) -> Classification {
    let FileScan {
        composition,
        largest,
        depth,
        extensions,
    } = scan_files(files);
    let structure = Structure::scan(files);
    let title = effective::resolve(name, files, &composition);
    let (mut content_type, mut confidence) =
        content::content_type(&title, &composition, structure, files);
    let detected = match fix.adult {
        Some(false) => None,
        _ => adult::detect_matched(
            name,
            &title.release,
            largest.map(|i| &files[i]),
            content_type,
            enrichment,
        ),
    };
    let adult_kind = match (detected, fix.adult) {
        // Is adult and a match agree: the matched kind, at the
        // correction's full confidence, so the match never lowers it.
        (Some((kind, _)), Some(true)) if enrichment.is_some() => Some((kind, 100)),
        (Some(d), _) => Some(d),
        (None, Some(true)) => Some((adult::forced_kind(content_type), 100)),
        (None, _) => None,
    }
    .map(|(kind, score)| {
        content_type = ContentType::Adult;
        confidence = score;
        kind
    });
    let junk = if fix.not_junk {
        Junk::default()
    } else {
        let mut j = junk::score(&title, &composition, structure, files);
        // Cracked software (owner §2.39): only a software release, so a
        // game, a track or a film with the word is never read as one.
        // The crack words are read from the text the release was parsed
        // from: the torrent's name, or the file or folder name an
        // uninformative name was resolved from.
        let source = title.resolved_from.as_deref().unwrap_or(name);
        if content_type == ContentType::Software && junk::cracked(source, &title.release) {
            j.add(JunkReason::Cracked);
        }
        j
    };
    Classification {
        composition,
        structure,
        title,
        content_type,
        confidence,
        adult_kind,
        junk,
        largest,
        depth: u16::try_from(depth).unwrap_or(u16::MAX),
        distinct_extensions: u16::try_from(extensions.len()).unwrap_or(u16::MAX),
    }
}
