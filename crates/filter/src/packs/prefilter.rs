//! A cheap first look at whether a pack rule can match a stored torrent,
//! for a scan over the library when a pack is switched on or an override
//! makes it hold more.
//!
//! [`Prefilter::may_match`] reads only the torrent's name, its file paths
//! and sizes: no classification and no release parse. Where it says
//! `false`, no version of the rule the [`super::manifest`] keeps matches
//! the torrent, in any reading of its text, with any Neutralize entries.
//! Where it says `true`, the caller runs the rule itself
//! ([`super::Ctx::matches`]).
//!
//! Each rule's test is a condition every match needs, read from the code
//! the rule and the classifier run ([`gate_kind`] names the kind for each
//! rule):
//!
//! - **The classifier's reasons and structure** are read from the kept
//!   name and every file, as the classifier reads them, and hold for every
//!   reading, since every reading is judged with the kept classification.
//! - **Words and extensions a rule reads from the name or a file** are
//!   tested on the kept text only when the torrent has no other reading
//!   ([`crate::readings::Other::is_some`]); otherwise that part is taken as
//!   met.
//! - **Words** are split and lowercased by the same function the rules use
//!   ([`lodestar_classify::crack::words`]), and read with no word blanked.
//!   Where a rule blanks Neutralize entries, it reads the blanked words
//!   alongside a condition on the raw text: the keyword words are a subset
//!   of the raw words, and MW-6 and UC-2 need the classifier's `cracked`
//!   reason, read from the raw text. The guards that keep a rule from
//!   matching are left out.
//! - **Every file** is read, not only the first [`crate::MATCH_FILES`] the
//!   rules read.
//!
//! The property test in this module holds it against every version of
//! every rule over generated names and file lists.

use lodestar_classify::crack;
use lodestar_classify::ext::{self, Category};
use lodestar_classify::{Composition, FileInfo, Structure};

use super::unauthorised_copy::{STRONG_MARKERS, WEAK_MARKERS};
use super::{
    EXECUTABLE, GAMES, HOW_TO, HUMAN_VERIFICATION, LURE_NAMES, NOTES, PackRule, SCAM_WORDS,
    SERVICES, SURVEY, UNLOCK_PASSWORD, UNLOCK_WORDS, site_advert, stuffed,
};
use crate::readings::Other;

/// What a rule's test reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateKind {
    /// The classifier's reasons, structure and file extensions: the same
    /// for every reading of the torrent's text.
    Kept,
    /// Words or extensions from the name or a file, tested only where the
    /// torrent has one reading, and the classifier's parts.
    OneReading,
    /// A test that lets most torrents through.
    Weak,
    /// No test: the rule itself runs for every torrent.
    Full,
    /// Matches only at commit, from what the writer counted (SP-3's
    /// flooding level, SP-4's original): never in a scan.
    AtCommit,
}

/// Each rule's kind of test. A rule added to [`PackRule`] needs an arm
/// here, and `every_rule_has_a_gate_decision` lists it.
pub fn gate_kind(rule: PackRule) -> GateKind {
    use PackRule::*;
    match rule {
        Mw1 | Mw2 | Mw6 | Uc2 | Lu1 | Lu3 | Fk2 | Fk4 | Fk5 => GateKind::Kept,
        Mw3 | Mw4 | Mw5 | Lu2 | Lu4 | Sp1 | Sp2 | Sc1 | Sc2 | Uc1 => GateKind::OneReading,
        Fk1 => GateKind::Weak,
        Uc3 => GateKind::Full,
        Sp3 | Sp4 => GateKind::AtCommit,
    }
}

/// Video files smaller than this can't be the HD release a name claims
/// (the classifier's `tiny-video` reason).
const TINY_HD_VIDEO: u64 = 40 * 1024 * 1024;

/// One torrent's name and files, read once for every rule's test.
#[derive(Debug)]
pub struct Prefilter<'a> {
    name: &'a str,
    files: &'a [FileInfo],
    /// Whether the torrent has another reading of its text.
    other_readings: bool,
    composition: Composition,
    structure: Structure,
    /// The largest video file, of the content files.
    largest_video: u64,
    /// A file whose dangerous extension follows another extension.
    double: bool,
    /// A file with a dangerous extension other than `.url`.
    dangerous: bool,
    /// A `.url` file.
    shortcut: bool,
    /// A small file whose name holds a lure.
    lure: bool,
    /// A file with an extension MW-3 and MW-4 read as a program.
    program: bool,
    /// Such a file whose name has one of MW-3's installer words.
    program_lure: bool,
    /// A `.scr` or `.pif` file.
    screensaver: bool,
    /// A note with LU-2's "how to open" words.
    how_to: bool,
    /// A note with LU-4's unlock words.
    unlock: bool,
    /// A crack word in the name or a path segment, read when a rule asks.
    crack: std::cell::OnceCell<bool>,
    /// The name's words, read when a rule asks.
    name_words: std::cell::OnceCell<Vec<String>>,
}

impl<'a> Prefilter<'a> {
    /// Reads `name` and `files` once. `other` is the torrent's other
    /// readings, as the engine plans them for its judgment
    /// ([`Other::of`] with the stored legacy encoding).
    ///
    /// [`Prefilter::may_match`] holds against a judgment whose facts are
    /// today's classification of this same `name` and `files`, with
    /// padding honoured as the store reads it
    /// ([`lodestar_classify::FileInfo::padding`]), and whose readings are
    /// `other`'s.
    pub fn new(name: &'a str, files: &'a [FileInfo], other: &Other<'_>) -> Prefilter<'a> {
        let other_readings = other.is_some();
        let mut p = Prefilter {
            name,
            files,
            other_readings,
            composition: Composition::default(),
            structure: Structure::scan(files),
            largest_video: 0,
            double: false,
            dangerous: false,
            shortcut: false,
            lure: false,
            program: false,
            program_lure: false,
            screensaver: false,
            how_to: false,
            unlock: false,
            crack: std::cell::OnceCell::new(),
            name_words: std::cell::OnceCell::new(),
        };
        for f in files {
            if f.padding {
                p.composition.add_padding(f.size);
                continue;
            }
            let file_name = f.name();
            let e = ext::extension(file_name);
            let e = e.as_ref().map_or("", |x| x.as_str());
            let category = ext::category_of(e);
            p.composition.add(category, f.size);
            if category == Category::Video {
                p.largest_video = p.largest_video.max(f.size);
            }
            if ext::is_dangerous(e) {
                let stem = file_name[..file_name.len() - e.len() - 1].trim_end();
                if ext::extension(stem).is_some() {
                    p.double = true;
                }
                if e == "url" {
                    p.shortcut = true;
                } else {
                    p.dangerous = true;
                }
            }
            if lodestar_classify::lure_hits(f).next().is_some() {
                p.lure = true;
            }
            if EXECUTABLE.contains(&e) {
                p.program = true;
                if !p.program_lure && !p.other_readings {
                    p.program_lure = crack::words(file_name)
                        .iter()
                        .any(|w| LURE_NAMES.contains(&w.as_str()));
                }
            }
            if e == "scr" || e == "pif" {
                p.screensaver = true;
            }
            if NOTES.contains(&e) && !p.other_readings && !(p.how_to && p.unlock) {
                let w = crack::words(file_name);
                p.how_to |= HOW_TO.iter().any(|h| w.windows(h.len()).any(|s| s == *h));
                p.unlock |= w.iter().any(|x| UNLOCK_WORDS.contains(&x.as_str()))
                    && (w.iter().any(|x| x == SURVEY)
                        || w.windows(2).any(|s| s == HUMAN_VERIFICATION)
                        || UNLOCK_PASSWORD.iter().all(|u| w.iter().any(|x| x == u)));
            }
        }
        p
    }

    /// Whether `rule` may match the torrent: `false` only where no version
    /// of it does.
    pub fn may_match(&self, rule: PackRule) -> bool {
        use PackRule::*;
        let c = &self.composition;
        let has = |cat: Category| c.get(cat).count > 0;
        let bytes = |cat: Category| c.get(cat).bytes > 0;
        let s = self.structure;
        let scene = s.contains(Structure::SFV) || s.contains(Structure::NFO);
        let disc_layout = s.contains(Structure::BLURAY) || s.contains(Structure::DVD);
        let disc = disc_layout || has(Category::Disc);
        // A name or files that claim media and lack it: the classifier's
        // `name-mismatch` and `archive-for-media` reasons.
        let missing = (!has(Category::Video) || !has(Category::Audio)) && !disc;
        let archive = c.dominant() == Some(Category::Archive);
        let archive_for_media =
            missing && archive && !s.contains(Structure::MULTIPART) && !s.contains(Structure::SFV);
        let tiny = has(Category::Video) && self.largest_video < TINY_HD_VIDEO;
        // A part read from the name or a file: met wherever the torrent
        // has another reading.
        let text = |met: &dyn Fn() -> bool| self.other_readings || met();
        match rule {
            Mw1 => self.double,
            Mw2 => self.dangerous,
            Mw3 => !disc_layout && text(&|| self.program_lure),
            Mw4 => tiny && text(&|| self.program),
            Mw5 => text(&|| self.screensaver),
            Mw6 | Uc2 => self.crack(),
            Lu1 => self.lure && archive_for_media,
            Lu2 => {
                !bytes(Category::Video)
                    && !bytes(Category::Audio)
                    && bytes(Category::Archive)
                    && text(&|| self.how_to)
            }
            Lu3 => self.shortcut,
            Lu4 => text(&|| self.unlock),
            Fk1 => c.total_count() > 0 && missing && !archive && !scene,
            Fk2 => tiny && !s.contains(Structure::SAMPLE),
            Fk4 => {
                (c.total_count() == 0 && c.padding.count > 0)
                    || (c.total_count() > 0 && c.total_bytes() == 0)
            }
            Fk5 => archive_for_media && !scene,
            Sp1 => text(&|| site_advert(self.name)),
            Sp2 => text(&|| stuffed(self.name)),
            Sc1 => text(&|| self.scam(|x| !GAMES.contains(&x))),
            Sc2 => text(&|| self.scam(|x| GAMES.contains(&x))),
            Uc1 => text(&|| {
                self.name_words().iter().any(|w| {
                    STRONG_MARKERS.contains(&w.as_str()) || WEAK_MARKERS.contains(&w.as_str())
                })
            }),
            Uc3 => true,
            Sp3 | Sp4 => false,
        }
    }

    fn name_words(&self) -> &[String] {
        self.name_words.get_or_init(|| crack::words(self.name))
    }

    /// SC-1 and SC-2's words: a service `which` takes and a scam word.
    fn scam(&self, which: impl Fn(&str) -> bool) -> bool {
        let w = self.name_words();
        w.iter()
            .any(|x| SERVICES.contains(&x.as_str()) && which(x.as_str()))
            && w.iter().any(|x| SCAM_WORDS.contains(&x.as_str()))
    }

    /// A crack word in the name or in any path segment: the classifier
    /// reads them from the name, or from the file or folder an
    /// uninformative name was resolved from.
    fn crack(&self) -> bool {
        *self.crack.get_or_init(|| {
            let any = |t: &str| crack::crack_words_in(&crack::words(t), t) > 0;
            any(self.name) || self.files.iter().flat_map(|f| &f.path).any(|seg| any(seg))
        })
    }
}

/// Whether any of `rules` may match a stored torrent named `name` with
/// `files` and other readings `other`, as `engine` applies its versions:
/// the exact check a library scan runs where [`Prefilter::may_match`]
/// lets a rule through.
///
/// It classifies the torrent as the re-judge of every stored torrent does
/// (with your Not junk correction, `not_junk`), and reads each rule's
/// applied versions on the torrent as it is, on each of its other
/// readings, and on its Adult reading. It reads no Neutralize entries and
/// no exceptions, which only take matches away, so it says `true` wherever
/// the judgment's rule matches. A torrent too large to read again in
/// another reading counts as a match.
pub fn scan_matches(
    engine: &crate::Engine,
    name: &str,
    files: &[FileInfo],
    other: &Other<'_>,
    not_junk: bool,
    rules: &[PackRule],
) -> bool {
    let fix = lodestar_classify::Correction {
        adult: None,
        not_junk,
    };
    let (_, class) = crate::reclassify::enrich_corrected(name, files, fix);
    let adult = class.as_adult();
    let matches = |name: &str, files: &[FileInfo]| {
        [&class, &adult].into_iter().any(|class| {
            let facts = crate::matcher::Facts {
                class,
                size: 0,
                piece_len: 0,
                flags: 0,
                discovered_at: 0,
                now: 0,
            };
            let item = crate::core::Item {
                hashes: &[],
                name,
                files,
                content_type: class.content_type,
            };
            let ctx = super::Ctx::new(&item, &facts, &[]);
            rules.iter().any(|r| {
                engine
                    .pack_versions
                    .applied_action(&engine.manifest, *r, &ctx)
                    .is_some()
            })
        })
    };
    if matches(name, files) {
        return true;
    }
    let mut hit = false;
    let read = other.each_view(|name, files| {
        hit = hit || matches(name, files);
    });
    hit || read.is_err()
}

#[cfg(test)]
mod tests;
