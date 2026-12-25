//! Narrowing which rules can match a torrent before any of them runs
//! (§20.8: under 50 µs per torrent at 10,000 rules).
//!
//! A query names text it can't match without: a word needs one of its
//! token texts in the torrent, a phrase each of its words, `group:x` that
//! tag. That is its [`Need`]; where several texts are each needed, the
//! rarest-looking stands for them, so fewer rules are looked at.
//!
//! A torrent's [`DocKeys`] are the hashes of every token text the search
//! tokenizer would produce for its name and files. A rule whose need isn't among them can't match, so it isn't
//! looked at. Those that are get the matcher's cheap check next
//! ([`crate::matcher`]), and only then the full match.
//!
//! The narrowing must never skip a rule that would match. For ASCII text
//! (most names) the keys come from a byte scan that produces exactly the
//! token texts [`tokenize`] does (property-tested against it); other text
//! goes through the tokenizer itself. Queries that no text narrows
//! (sizes, extensions, prefixes, negations) are always looked at.

use std::cell::OnceCell;

use lodestar_classify::{Classification, FileInfo};
use lodestar_search::Node;
use lodestar_search::query::{TagKey, TextField};
use lodestar_search::tokenizer::{MAX_TOKEN_BYTES, TokKind, tokenize};

/// A torrent's tag keys, built on first use.
pub(crate) type Tags<'a, 't> = &'a dyn Fn() -> &'t IdSet;

use crate::hash::{IdMap, IdSet, fmix64, fnv_byte, fnv_start, term_hash};
use crate::matcher::{Compiled, Spelled, compile, gate};
use crate::rules::UserRule;

/// What a query can't match without.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Need {
    /// Nothing narrows it: always evaluated.
    Always,
    /// It can't match anything.
    Never,
    /// One of these keys must be in the torrent.
    Any(Vec<u64>),
}

/// A second condition a rule can't match without, checked while its
/// rules are marked, so the commonest shapes on common words (`"mkv
/// 1080p"`, `1080p size:>3TB`, `x264 type:software`, `x264 -1080p`,
/// `webd*`, `~matrx`) are turned away without reading the rule. Each
/// answers a clause every match needs, from what the torrent has: some
/// as the cheap check would ([`crate::matcher`]), some exactly from its
/// distinct token texts, compared byte for byte. So a gate says *no*
/// only where the full match must.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Gate {
    None,
    /// The torrent's size (`size:`) within these, inclusive.
    Size(u64, u64),
    /// A file's size within these (`file:(… size:…)`).
    FileSize(u64, u64),
    /// This tag.
    Tag(u64),
    /// These two token texts in a row (a phrase's first two words).
    Pair(u64, u64),
    /// Not the word, clause `i` of the rule set's gate clauses: a word
    /// anywhere, so a negated word the torrent has turns the rule away
    /// (unless it's a neutralized word, which never counts).
    Lacks(u32),
    /// Some token text starts with the prefix of clause `i`.
    Prefix(u32),
    /// Some token text could be within the fuzzy word of clause `i`'s
    /// distance, by its length and characters.
    Fuzzy(u32),
    /// The NEAR of clause `i` could be here: each word, and close enough
    /// by the nearness the scan recorded.
    Near(u32),
    /// The titles have the word of clause `i`.
    Title(u32),
}

impl Gate {
    /// Of two gates a rule has, whether this one is the better: cheaper
    /// to check, and turning more away.
    fn rank(self) -> u8 {
        match self {
            Gate::None => 0,
            Gate::Pair(..) => 1,
            Gate::Prefix(_) | Gate::Fuzzy(_) | Gate::Near(_) => 2,
            Gate::Lacks(_) | Gate::Title(_) => 3,
            Gate::Tag(_) => 4,
            Gate::Size(..) | Gate::FileSize(..) => 5,
        }
    }

    /// The gate clause it reads, if any.
    fn clause(self) -> Option<u32> {
        match self {
            Gate::Lacks(i) | Gate::Prefix(i) | Gate::Fuzzy(i) | Gate::Near(i) | Gate::Title(i) => {
                Some(i)
            }
            _ => None,
        }
    }

    pub(crate) fn better(self, other: Gate) -> Gate {
        if other.rank() > self.rank() {
            other
        } else {
            self
        }
    }
}

/// How rare a need looks: the shortest of its texts, or 0 for words
/// most release names have (`1080p`, `mkv`, `web`, numbers, one or two
/// letters). Of an AND's needs, the index keys a rule on the rarest, so
/// `1080p cam` is looked at only for torrents that have `cam`. Any need
/// is correct; this only decides how many rules a torrent meets.
fn rarity(text: &str) -> usize {
    const COMMON: &[&str] = &[
        "mkv", "mp4", "avi", "m4v", "ts", "srt", "sub", "subs", "idx", "ass", "nfo", "txt", "jpg",
        "png", "sfv", "sample", "web", "webdl", "webrip", "bluray", "bdrip", "brrip", "hdtv",
        "dvdrip", "remux", "x264", "x265", "h264", "h265", "hevc", "avc", "av1", "xvid", "aac",
        "ac3", "eac3", "dts", "ddp", "dd+", "atmos", "truehd", "flac", "mp3", "hdr", "hdr10", "dv",
        "uhd", "proper", "repack", "internal", "complete", "season", "episode", "the", "and", "of",
        "eng", "multi", "subbed", "dubbed",
    ];
    let digits = text.bytes().all(|b| b.is_ascii_digit());
    // Resolutions, seasons and episodes: 1080p, s01, e02.
    let numbered = |p: &[u8]| {
        text.len() > 1
            && text.bytes().take(1).all(|b| p.contains(&b))
            && text.bytes().skip(1).all(|b| b.is_ascii_digit())
    };
    let resolution =
        text.ends_with('p') && text[..text.len() - 1].bytes().all(|b| b.is_ascii_digit());
    if text.len() <= 2 || digits || resolution || numbered(b"se") || COMMON.contains(&text) {
        0
    } else {
        text.chars().count()
    }
}

/// [`Need::Any`] with how rare its keys look: the commonest of them,
/// since any one present admits the rule.
type Keyed = (Vec<u64>, usize);

/// Words longer than this (in chars) aren't split (the tokenizer's
/// `MAX_SPLIT_CHARS`).
const MAX_SPLIT_CHARS: usize = 24;

/// A tag's key, apart from text keys.
pub(crate) fn tag_key(tag: &str) -> u64 {
    let mut h = fnv_start();
    for b in b"\x01tag\x01".iter().chain(tag.as_bytes()) {
        h = fnv_byte(h, *b);
    }
    fmix64(h)
}

/// The need of a query. Inside `file:(…)`, every text field reads that
/// file's name or path, so titles narrow there too.
pub(crate) fn need(node: &Node) -> Need {
    match need_in(node, false) {
        Ok(Some((keys, _))) => Need::Any(keys),
        Ok(None) => Need::Always,
        Err(()) => Need::Never,
    }
}

/// Of keys that are all needed, whether `k` narrows better than `b`:
/// rarer, then fewer.
fn better(k: &Keyed, b: &Keyed) -> bool {
    (k.1, std::cmp::Reverse(k.0.len())) > (b.1, std::cmp::Reverse(b.0.len()))
}

/// `Ok(None)` for nothing narrowing it, `Err` for never matching.
fn need_in(node: &Node, in_file: bool) -> Result<Option<Keyed>, ()> {
    let text = |field: &TextField| in_file || *field != TextField::Title;
    let any = |texts: Vec<String>| -> Result<Option<Keyed>, ()> {
        let rare = texts.iter().map(|t| rarity(t)).min().ok_or(())?;
        Ok(Some((texts.iter().map(|t| term_hash(t)).collect(), rare)))
    };
    // The rarest of several keys, all of which are needed.
    let rarest = |texts: Vec<String>| -> Result<Option<Keyed>, ()> {
        let t = texts.into_iter().max_by_key(|t| rarity(t)).ok_or(())?;
        any(vec![t])
    };
    match node {
        Node::And { of } => {
            let mut best: Option<Keyed> = None;
            for n in of {
                if let Some(k) = need_in(n, in_file)?
                    && best.as_ref().is_none_or(|b| better(&k, b))
                {
                    best = Some(k);
                }
            }
            Ok(best)
        }
        Node::Or { of } => {
            let mut keys = Vec::new();
            let mut rare = usize::MAX;
            for n in of {
                match need_in(n, in_file) {
                    Err(()) => {}
                    Ok(None) => return Ok(None),
                    Ok(Some((k, r))) => {
                        keys.extend(k);
                        rare = rare.min(r);
                    }
                }
            }
            if keys.is_empty() {
                Err(())
            } else {
                Ok(Some((keys, rare)))
            }
        }
        // A whole or compound token, or the parts in a row: every part
        // is needed then, so the rarest of them stands for them.
        Node::Word { field, word } if text(field) => {
            let q = tokenize(word);
            let mut texts: Vec<String> = q
                .iter()
                .filter(|t| t.kind != TokKind::Part)
                .map(|t| t.text.clone())
                .collect();
            if let Some(p) = q
                .iter()
                .filter(|t| t.kind == TokKind::Part)
                .max_by_key(|t| rarity(&t.text))
            {
                texts.push(p.text.clone());
            }
            any(texts)
        }
        Node::Phrase { field, text: t } if text(field) => rarest(
            tokenize(t)
                .into_iter()
                .filter(|t| t.kind == TokKind::Part)
                .map(|t| t.text)
                .collect(),
        ),
        // Every word is needed, each as a word is: a covering form, or
        // its parts (the rarest standing for them). The rarest word's
        // keys stand for the NEAR, as in an AND.
        Node::Near { field, words, .. } if text(field) => {
            let mut best: Option<Keyed> = None;
            for w in words {
                let (parts, mut texts) = crate::matcher::near_operand(w);
                texts.extend(parts.into_iter().max_by_key(|t| rarity(t)));
                let Some(k) = any(texts)? else { continue };
                if best.as_ref().is_none_or(|b| better(&k, b)) {
                    best = Some(k);
                }
            }
            Ok(best)
        }
        Node::File { of } => need_in(of, true),
        Node::Tag { key, any } => {
            if any.is_empty() {
                return Err(());
            }
            // Release groups are rare; types, resolutions and codecs aren't.
            let rare = match key {
                lodestar_search::query::TagKey::Group => {
                    any.iter().map(|v| v.chars().count()).min().unwrap_or(0)
                }
                _ => 0,
            };
            Ok(Some((
                any.iter()
                    .map(|v| tag_key(&format!("{}:{v}", key.as_str())))
                    .collect(),
                rare,
            )))
        }
        _ => Ok(None),
    }
}

/// The keys of one torrent: its token texts, and which could follow
/// which.
#[derive(Debug, Default)]
pub(crate) struct DocKeys {
    /// Each token text's hash, with the vocabulary entry of its text.
    text: IdMap<u32>,
    pairs: Bloom,
    /// The first two, three and four characters of every token text.
    starts: Bloom,
    /// Each distinct token text, for prefixes and fuzzy words.
    vocabulary: Vocabulary,
    /// The vocabulary by its texts' first two, three and four characters'
    /// keys, sorted, made on first use: a prefix reads only the texts that
    /// start like it.
    by_start: [OnceCell<Vec<(u64, u32)>>; 3],
    /// How close a rule set's NEAR terms came, when the scan was given
    /// them.
    near: Option<Nearness>,
    /// The characters ([`char_set`]) of the texts of each length, made on
    /// first use.
    by_length: OnceCell<Vec<u64>>,
    /// The two-character pairs the texts have, made on first use.
    char_pairs: OnceCell<CharPairs>,
    /// [`DocKeys::by_chars`].
    by_chars: OnceCell<ByChars>,
    /// [`DocKeys::length_windows`].
    lengths: OnceCell<[[u64; LENGTHS]; 2]>,
}

impl DocKeys {
    #[cfg(test)]
    pub(crate) fn new(name: &str, files: &[FileInfo]) -> DocKeys {
        DocKeys::with_near(name, files, None)
    }

    /// [`DocKeys::new`], recording how close `near`'s terms come.
    pub(crate) fn with_near(
        name: &str,
        files: &[FileInfo],
        near: Option<&std::sync::Arc<NearTerms>>,
    ) -> DocKeys {
        DocKeys::scanned(name, files, near, true)
    }

    /// [`DocKeys::with_near`], remembering what each word came after
    /// (`names`) or not, which gives the same keys.
    fn scanned(
        name: &str,
        files: &[FileInfo],
        near: Option<&std::sync::Arc<NearTerms>>,
        names: bool,
    ) -> DocKeys {
        let bytes = name.len()
            + files
                .iter()
                .take(crate::MATCH_FILES)
                .flat_map(|f| &f.path)
                .map(|s| s.len() + 1)
                .sum::<usize>();
        let blooms = 2 * Bloom::size_for(bytes);
        // Without room for them the keys are of nothing.
        let (name, files, bytes) = if crate::memory::take(blooms) {
            (name, files, bytes)
        } else {
            ("", &[][..], 0)
        };
        let (counted, mut asked) = (crate::memory::counted(), 0);
        let mut scan = Scan {
            out: IdMap::with_capacity_and_hasher(256, Default::default()),
            pairs: Bloom::for_text(bytes),
            starts: Bloom::for_text(bytes),
            // Room for a typical torrent's distinct texts, so they're
            // rarely moved as they grow.
            vocabulary: Vocabulary {
                buf: String::with_capacity(bytes.min(4096)),
                words: Vec::with_capacity(128),
                crowded: Default::default(),
            },
            seen: [0; SEEN],
            words: Vec::with_capacity(128),
            places: vec![At::default(); 2],
            behind: false,
            names,
            at: At::default(),
            near: near.map(|terms| Nearness {
                terms: terms.clone(),
                closest: IdMap::default(),
                overflow: false,
            }),
            recent: Recent::default(),
            near_words: Vec::new(),
        };
        scan.text(name);
        // A path's segments are joined by '/', which never joins tokens,
        // so each segment is scanned on its own, continuing the path's
        // positions. Folders already scanned add nothing new, so the scan
        // picks up where the longest of them ended (a season's episodes
        // and their subtitles alternate between two folders).
        let mut folders = Folders::default();
        for f in files.iter().take(crate::MATCH_FILES) {
            let Some((file, dirs)) = f.path.split_last() else {
                continue;
            };
            // What it holds by now, three times: each part may grow with
            // the next text, the larger one beside the smaller. The rest is
            // for what's made of the words on first use.
            if counted {
                let most = 3 * scan.bytes();
                if most > asked {
                    if !crate::memory::take(most - asked) {
                        break;
                    }
                    asked = most;
                }
            }
            let (known, at) = folders.longest(dirs, &mut scan.recent);
            scan.at = at;
            for k in known..dirs.len() {
                scan.text(&dirs[k]);
                let recent = scan.near.is_some().then_some(&scan.recent);
                folders.add(&dirs[..=k], scan.at, recent);
            }
            scan.text(file);
        }
        DocKeys {
            text: scan.out,
            pairs: scan.pairs,
            starts: scan.starts,
            vocabulary: scan.vocabulary,
            by_start: Default::default(),
            near: scan.near,
            by_length: OnceCell::new(),
            char_pairs: OnceCell::new(),
            by_chars: OnceCell::new(),
            lengths: OnceCell::new(),
        }
    }

    /// Each distinct token text of the name and the paths.
    #[cfg(test)]
    pub(crate) fn vocabulary(&self) -> impl Iterator<Item = &str> {
        let v = &self.vocabulary;
        v.words.iter().map(|w| v.text(w))
    }

    /// The distinct token texts that could start with `prefix`, whose
    /// [`start_key`] is `key`: those whose first characters' key is the
    /// same (every text for a prefix of fewer than two characters).
    pub(crate) fn vocabulary_starting(
        &self,
        prefix: &str,
        key: Option<u64>,
    ) -> impl Iterator<Item = &str> + '_ {
        let v = &self.vocabulary;
        let run: &[(u64, u32)] = match key {
            None => &[],
            Some(key) => {
                let n = prefix.chars().count().clamp(2, 4) - 2;
                let sorted = self.by_start[n].get_or_init(|| sorted_starts(v, n));
                let from = sorted.partition_point(|e| e.0 < key);
                let to = sorted.partition_point(|e| e.0 <= key);
                &sorted[from..to]
            }
        };
        let every = key.is_none();
        v.words
            .iter()
            .filter(move |_| every)
            .chain(run.iter().map(|&(_, i)| &v.words[i as usize]))
            .map(|w| v.text(w))
    }

    /// Whether some token text could be within `distance` edits of a word
    /// `chars` long with characters `has`. An edit drops at most one of
    /// the word's characters (or folded character bits), so such a text
    /// lacks at most `distance` of them, and so do all the texts of its
    /// length together.
    pub(crate) fn could_be_near(&self, word: &[char], has: u64, distance: usize) -> bool {
        near_in(self.by_length(), word.len(), has, distance)
            && pairs_could(self.char_pairs(), char_pairs(word), word.len(), distance)
    }

    /// The characters of the texts of each length and those within one
    /// edit of it (`[0]`), or two (`[1]`), lengths past the table's end
    /// together at its last, made on first use.
    fn length_windows(&self) -> &[[u64; LENGTHS]; 2] {
        self.lengths.get_or_init(|| {
            let mut by = [0u64; LENGTHS];
            for (n, &u) in self.by_length().iter().enumerate() {
                by[n.min(LENGTHS - 1)] |= u;
            }
            windows_of(&by)
        })
    }

    /// The two-character pairs the token texts have, made on first use.
    fn char_pairs(&self) -> &CharPairs {
        self.char_pairs.get_or_init(|| {
            let v = &self.vocabulary;
            crate::work::tick(v.buf.len());
            let mut have: CharPairs = Box::new([0; NO_PAIR as usize + 1]);
            for w in &v.words {
                let text = v.text(w);
                if text.is_ascii() {
                    // Most texts: classes read from a table.
                    for p in text.as_bytes().windows(2) {
                        let (a, b) = (
                            ASCII_CLASS[usize::from(p[0])],
                            ASCII_CLASS[usize::from(p[1])],
                        );
                        have[usize::from(a) * 64 + usize::from(b)] = 1;
                    }
                    continue;
                }
                let mut chars = text.chars();
                let Some(mut a) = chars.next() else { continue };
                for b in chars {
                    have[(char_class(a) * 64 + char_class(b)) as usize] = 1;
                    a = b;
                }
            }
            have
        })
    }

    /// The characters ([`char_set`]) of the texts of each length.
    fn by_length(&self) -> &[u64] {
        self.by_length.get_or_init(|| {
            let v = &self.vocabulary;
            crate::work::tick(v.words.len());
            let lengths = v.words.iter().map(|w| w.chars as usize + 1).max();
            let mut out = vec![0u64; lengths.unwrap_or(0)];
            for w in &v.words {
                out[w.chars as usize] |= w.has;
            }
            out
        })
    }

    /// How close the rule set's NEAR terms came, if recorded.
    pub(crate) fn nearness(&self) -> Option<&Nearness> {
        self.near.as_ref()
    }

    /// Whether some token text starts with `prefix`, whose [`start_key`]
    /// is `key`: [`DocKeys::vocabulary_starting`] for one answer.
    pub(crate) fn has_prefix(&self, prefix: &str, key: u64) -> bool {
        self.texts_starting(start_index(prefix), key)
            .any(|t| t.starts_with(prefix))
    }

    /// The token texts whose first `n + 2` characters' key is `key`.
    fn texts_starting(&self, n: usize, key: u64) -> impl Iterator<Item = &str> {
        let v = &self.vocabulary;
        let sorted = self.by_start[n].get_or_init(|| sorted_starts(v, n));
        let from = sorted.partition_point(|e| e.0 < key);
        sorted[from..]
            .iter()
            .take_while(move |e| e.0 == key)
            .map(|&(_, i)| v.text(&v.words[i as usize]))
    }

    /// Whether `text`, whose hash is `hash`, is one of the token texts,
    /// compared byte for byte.
    pub(crate) fn has_exact(&self, hash: u64, text: &str) -> bool {
        self.text
            .get(&hash)
            .is_some_and(|&i| self.vocabulary.find(i, Piece::Str(text)).is_ok())
    }

    /// The distinct token texts within `distance` characters of `chars`
    /// long and within `2 × distance` bits of [`char_set`] `has`: those
    /// an edit distance could put within `distance`.
    pub(crate) fn vocabulary_near(
        &self,
        chars: usize,
        has: u64,
        distance: usize,
    ) -> impl Iterator<Item = &str> {
        let v = &self.vocabulary;
        let ByChars {
            order,
            has: order_has,
            starts,
        } = self.by_chars();
        // Only the lengths within the distance.
        let lo = starts.get(chars.saturating_sub(distance)).copied();
        let hi = starts.get(chars + distance + 1).copied();
        let run = match (lo, hi) {
            (Some(lo), hi) => lo as usize..hi.map_or(order.len(), |h| h as usize),
            (None, _) => 0..0,
        };
        crate::work::tick(run.len() + 1);
        // The characters read in a row, beside the order: the test reads
        // no entry it turns away.
        order[run.clone()]
            .iter()
            .zip(&order_has[run])
            .filter(move |&(_, &h)| bits_at_most(h ^ has, 2 * distance))
            .map(|(&i, _)| v.text(&v.words[i as usize]))
    }

    /// The vocabulary in order of length, and where each length starts
    /// in it, made on first use.
    fn by_chars(&self) -> &ByChars {
        self.by_chars.get_or_init(|| {
            let v = &self.vocabulary;
            crate::work::tick(v.words.len());
            // A counting sort: lengths are few and small.
            let longest = v.words.iter().map(|w| w.chars as usize).max().unwrap_or(0);
            let mut starts = vec![0u32; longest + 2];
            for w in &v.words {
                starts[w.chars as usize + 1] += 1;
            }
            for k in 1..starts.len() {
                starts[k] += starts[k - 1];
            }
            let mut next = starts.clone();
            let mut order = vec![0u32; v.words.len()];
            let mut has = vec![0u64; v.words.len()];
            for (i, w) in v.words.iter().enumerate() {
                let at = &mut next[w.chars as usize];
                order[*at as usize] = i as u32;
                has[*at as usize] = w.has;
                *at += 1;
            }
            ByChars { order, has, starts }
        })
    }

    /// Whether some token text could start with the text [`start_key`]
    /// was given.
    pub(crate) fn could_start(&self, key: u64) -> bool {
        self.starts.contains(key)
    }

    /// Whether token `b` could follow token `a` in the name or a path.
    pub(crate) fn could_follow(&self, a: u64, b: u64) -> bool {
        self.pairs.contains(pair(a, b))
    }

    #[cfg(test)]
    fn has(&self, key: u64, tags: &IdSet) -> bool {
        self.text.contains_key(&key) || tags.contains(&key)
    }

    /// Whether a token text with this hash is in the name or a path.
    pub(crate) fn has_text(&self, key: u64) -> bool {
        self.text.contains_key(&key)
    }

    /// Whether a query with this need could match.
    #[cfg(test)]
    pub(crate) fn admits(&self, need: &Need, tags: &IdSet) -> bool {
        match need {
            Need::Always => true,
            Need::Never => false,
            Need::Any(keys) => keys.iter().any(|k| self.has(*k, tags)),
        }
    }
}

/// [`tag_key`] of `key:value` as [`lodestar_search::DocEnrichment`]'s tags
/// have it, the value lowercased.
fn tag_key_of(key: TagKey, value: &str) -> u64 {
    if !value.is_ascii() {
        return tag_key(&format!("{}:{}", key.as_str(), value.to_lowercase()));
    }
    let tag = b"\x01tag\x01".iter().chain(key.as_str().as_bytes());
    let h = tag.chain(b":").fold(fnv_start(), |h, b| fnv_byte(h, *b));
    let value = value.bytes().map(|b| b.to_ascii_lowercase());
    fmix64(value.fold(h, fnv_byte))
}

/// The tag keys of the enrichment `class`'s record gives, without making
/// it.
pub(crate) fn class_tag_keys(class: &Classification) -> IdSet {
    let mut keys = IdSet::default();
    lodestar_search::class_tags(class, |key, value| {
        keys.insert(tag_key_of(key, value));
    });
    keys
}

/// The tag keys of an enrichment, which [`class_tag_keys`] are checked
/// against.
#[cfg(any(test, debug_assertions))]
pub(crate) fn tag_keys(e: Option<&lodestar_search::DocEnrichment>) -> IdSet {
    e.map(|e| e.tags.iter().map(|t| tag_key(t)).collect())
        .unwrap_or_default()
}

/// The widest NEAR window (`words + slop - 1` positions) a torrent's scan
/// records nearness for. Wider NEARs are left to the full match.
pub(crate) const MAX_WINDOW: u32 = 8;

/// The token texts a rule set's NEAR words are made of, and the widest
/// window among them: a torrent's scan records how close each two of
/// these come, so a NEAR whose words never come within its window is
/// turned away without reading the paths (§20.8).
#[derive(Debug, Default)]
pub(crate) struct NearTerms {
    /// Each term's number.
    terms: IdMap<u32>,
    /// The pairs of terms some NEAR asks about ([`both`]): its first
    /// word's against each other word's. Only these are recorded.
    pairs: IdSet,
    /// The same pairs by the terms' numbers, as a bit matrix, for up to
    /// [`MATRIX_TERMS`] terms: one bit test per pair while scanning.
    matrix: Vec<u64>,
    window: u32,
}

/// Terms [`NearTerms::matrix`] is kept for (8 KiB of bits).
const MATRIX_TERMS: usize = 256;

impl NearTerms {
    /// The number of term `h`, added if it's new.
    fn term(&mut self, h: u64) -> u32 {
        let n = self.terms.len() as u32;
        *self.terms.entry(h).or_insert(n)
    }

    /// Asks about terms `a` and `b`, both added.
    fn ask(&mut self, a: u64, b: u64) {
        self.term(a);
        self.term(b);
        self.pairs.insert(both(a, b));
    }

    /// Lays the asked pairs out as a matrix, when there are few terms.
    fn seal(&mut self) {
        let n = self.terms.len();
        if n > MATRIX_TERMS {
            return;
        }
        self.matrix = vec![0; (n * n).div_ceil(64)];
        let terms: Vec<(u64, u32)> = self.terms.iter().map(|(&h, &i)| (h, i)).collect();
        for &(a, i) in &terms {
            for &(b, j) in &terms {
                if self.pairs.contains(&both(a, b)) {
                    let bit = i as usize * n + j as usize;
                    self.matrix[bit / 64] |= 1 << (bit % 64);
                }
            }
        }
    }

    /// Whether terms numbered `i` and `j` (hashes `a`, `b`) are asked
    /// about.
    #[inline]
    fn asks(&self, i: u32, j: u32, a: u64, b: u64) -> bool {
        if self.matrix.is_empty() {
            return self.pairs.contains(&both(a, b));
        }
        let bit = i as usize * self.terms.len() + j as usize;
        self.matrix[bit / 64] & (1 << (bit % 64)) != 0
    }
}

impl NearTerms {
    /// The terms of the NEARs among `queries` whose window is at most
    /// [`MAX_WINDOW`], or `None` without any.
    pub(crate) fn of<'q>(queries: impl Iterator<Item = &'q Compiled>) -> Option<NearTerms> {
        let mut near = NearTerms::default();
        for q in queries {
            crate::matcher::near_words(q, &mut |words, span| {
                if span >= 1 && span - 1 <= MAX_WINDOW {
                    let Some((first, rest)) = words.split_first() else {
                        return;
                    };
                    for w in rest {
                        for &x in first {
                            for &y in w {
                                near.ask(x, y);
                            }
                        }
                    }
                    for &h in words.iter().flatten() {
                        near.term(h);
                    }
                    near.window = near.window.max(span - 1);
                }
            });
        }
        near.seal();
        (!near.terms.is_empty()).then_some(near)
    }
}

/// Positions an occurrence may come behind the furthest seen. Each word's
/// are noted in position order, but a join's compound sits at the
/// previous word's first position, after that word's later parts: a word
/// a join takes has at most four letters, which split into at most three
/// parts (`aBcD` is `a`, `Bc`, `D`), so it lags at most two. One more to
/// spare.
const LAG: u32 = 3;

/// Occurrences [`Recent`] keeps: the window's positions, the lag's and
/// one more, at most four tokens each (a word or part, its whole form, a
/// plus and a join), with room to spare.
const RECENT: usize = 4 * (MAX_WINDOW as usize + LAG as usize + 1) + 4;

/// Recent occurrences of the NEAR terms in the text being scanned, kept
/// in place so copying it for a folder allocates nothing.
#[derive(Debug, Clone, Copy)]
struct Recent {
    /// Each occurrence: its term, the term's number, its position.
    ring: [(u64, u32, u32); RECENT],
    len: usize,
    furthest: u32,
}

impl Default for Recent {
    fn default() -> Recent {
        Recent {
            ring: [(0, 0, 0); RECENT],
            len: 0,
            furthest: 0,
        }
    }
}

impl Recent {
    fn get(&self) -> &[(u64, u32, u32)] {
        &self.ring[..self.len]
    }

    fn clear(&mut self) {
        self.len = 0;
        self.furthest = 0;
    }

    /// Copies `other`'s occurrences, not its spare room.
    fn copy(&mut self, other: &Recent) {
        self.ring[..other.len].copy_from_slice(other.get());
        self.len = other.len;
        self.furthest = other.furthest;
    }
}

/// The order-free key of two terms.
fn both(a: u64, b: u64) -> u64 {
    pair(a.min(b), a.max(b))
}

/// The closest each two of a rule set's NEAR terms came in one text.
#[derive(Debug)]
pub(crate) struct Nearness {
    terms: std::sync::Arc<NearTerms>,
    closest: IdMap<u8>,
    /// More occurrences in a window than [`RECENT`] can hold (a text the
    /// tokenizer gives more tokens a position): nothing is told from the
    /// nearness then.
    overflow: bool,
}

impl Nearness {
    /// Whether nearness was recorded for this term: if not, nothing can
    /// be told from it.
    /// The number of term `h`, if it's one.
    fn id(&self, h: u64) -> Option<u32> {
        self.terms.terms.get(&h).copied()
    }

    pub(crate) fn covers(&self, h: u64) -> bool {
        self.terms.terms.contains_key(&h)
    }

    pub(crate) fn window(&self) -> u32 {
        self.terms.window
    }

    /// Whether terms `a` and `b` came within `d` positions of each other
    /// in one text, for terms it [`covers`](Nearness::covers) and `d` up
    /// to its window. A term is within 0 of itself wherever it is, and a
    /// pair no NEAR of the rule set asks about isn't recorded, so it may
    /// be anywhere.
    pub(crate) fn within(&self, a: u64, b: u64, d: u32) -> bool {
        let key = both(a, b);
        a == b
            || self.overflow
            || !self.terms.pairs.contains(&key)
            || self.closest.get(&key).is_some_and(|&c| u32::from(c) <= d)
    }

    /// Notes an occurrence of `h` at `pos` in the text `recent` follows;
    /// `known` is its term's number when the caller has it.
    fn occur(&mut self, recent: &mut Recent, h: u64, pos: u32, known: Option<u32>) {
        let Some(id) = known.or_else(|| self.terms.terms.get(&h).copied()) else {
            return;
        };
        let w = self.terms.window;
        crate::work::tick(recent.len + 1);
        for &(x, xid, q) in recent.get() {
            let d = pos.abs_diff(q);
            if d > w || !self.terms.asks(xid, id, x, h) {
                continue;
            }
            let c = self.closest.entry(both(x, h)).or_insert(u8::MAX);
            *c = (*c).min(d as u8);
        }
        recent.furthest = recent.furthest.max(pos);
        // An occurrence still to come lies at most LAG before the
        // furthest, so anything further back than the window is done.
        // Not quite in position order (compounds come late), so any entry
        // may be the one to go.
        let keep = recent.furthest.saturating_sub(w + LAG);
        if recent.get().iter().any(|e| e.2 < keep) {
            let mut n = 0;
            for i in 0..recent.len {
                if recent.ring[i].2 >= keep {
                    recent.ring[n] = recent.ring[i];
                    n += 1;
                }
            }
            recent.len = n;
        }
        if recent.len == RECENT {
            self.overflow = true;
            return;
        }
        recent.ring[recent.len] = (h, id, pos);
        recent.len += 1;
    }
}

/// Folders a scan remembers, and how deep: deeper ones continue from
/// their remembered start, so a path costs a comparison of at most its
/// first [`FOLDER_DEPTH`] segments against each, whatever its depth.
const FOLDERS: usize = 8;
const FOLDER_DEPTH: usize = 4;

/// Folders already scanned, with where the scan stood after each, and
/// its recent NEAR terms when it records them.
#[derive(Default)]
struct Folders<'a> {
    seen: [(&'a [String], At); FOLDERS],
    recent: Vec<Recent>,
    next: usize,
}

impl<'a> Folders<'a> {
    /// How many of `dirs`' first segments were scanned as a folder, and
    /// where the scan stood after them, into `recent` too (the start of
    /// a path for none).
    fn longest(&self, dirs: &[String], recent: &mut Recent) -> (usize, At) {
        for k in (1..=dirs.len().min(FOLDER_DEPTH)).rev() {
            if let Some(i) = self.seen.iter().position(|(f, _)| *f == &dirs[..k]) {
                if let Some(r) = self.recent.get(i) {
                    recent.copy(r);
                }
                return (k, self.seen[i].1);
            }
        }
        recent.clear();
        (0, At::default())
    }

    /// Remembers a folder; `recent` only when the scan records nearness.
    fn add(&mut self, folder: &'a [String], at: At, recent: Option<&Recent>) {
        if folder.len() <= FOLDER_DEPTH {
            self.seen[self.next] = (folder, at);
            if let Some(r) = recent {
                if self.recent.is_empty() {
                    self.recent = vec![Recent::default(); FOLDERS];
                }
                self.recent[self.next].copy(r);
            }
            self.next = (self.next + 1) % FOLDERS;
        }
    }
}

/// Slots of the word cache.
const SEEN: usize = 512;

/// A set of pair keys that may answer *yes* for a key never added
/// (about 2% of the time at its sizing), never *no* for one that was:
/// a *no* is all the cheap check relies on.
#[derive(Debug, Default)]
struct Bloom {
    bits: Vec<u64>,
}

impl Bloom {
    /// Sized for a text of `bytes`: eight bits per byte, a little more
    /// than enough for its pairs, at least 8,192.
    fn for_text(bytes: usize) -> Bloom {
        Bloom {
            bits: vec![0; Bloom::size_for(bytes) / 8],
        }
    }

    /// The bytes [`Bloom::for_text`] takes.
    fn size_for(bytes: usize) -> usize {
        (bytes * 8).next_power_of_two().clamp(1 << 13, 1 << 23) / 8
    }

    /// The two bits of a key.
    fn probes(&self, key: u64) -> [(usize, u64); 2] {
        let mask = self.bits.len() * 64 - 1;
        let bit = |h: u64| {
            let i = h as usize & mask;
            (i / 64, 1u64 << (i % 64))
        };
        [bit(key), bit(key.rotate_right(32))]
    }

    fn insert(&mut self, key: u64) {
        for (w, b) in self.probes(key) {
            self.bits[w] |= b;
        }
    }

    fn contains(&self, key: u64) -> bool {
        self.bits.is_empty() || self.probes(key).iter().all(|&(w, b)| self.bits[w] & b != 0)
    }
}

/// The key of a text's first two, three or four characters, as
/// [`DocKeys::could_start`] asks it: the text's own first `min(4, len)`
/// characters, or `None` for a text of fewer than two.
pub(crate) fn start_key(text: &str) -> Option<u64> {
    let n = text.chars().count().min(4);
    (n >= 2).then(|| {
        let end = text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
        starts_hash(text[..end].bytes())
    })
}

fn starts_hash(bytes: impl Iterator<Item = u8>) -> u64 {
    fmix64(bytes.fold(fnv_start() ^ 0x5354_4152_5453, fnv_byte))
}

/// The characters a text has, as bits: one per letter and digit, and
/// others folded onto the rest.
pub(crate) fn char_set(text: &str) -> u64 {
    text.chars().fold(0, |m, c| m | char_bit(c))
}

fn char_bit(c: char) -> u64 {
    1 << char_class(c)
}

/// A character's bit in [`char_set`]: letters and digits each their own,
/// others folded onto the rest.
fn char_class(c: char) -> u32 {
    match c {
        'a'..='z' => c as u32 - 'a' as u32,
        '0'..='9' => 26 + c as u32 - '0' as u32,
        _ => 36 + c as u32 % 28,
    }
}

/// [`char_class`] of each ASCII character.
const ASCII_CLASS: [u8; 128] = {
    let mut t = [0u8; 128];
    let mut c = 0;
    while c < 128 {
        t[c] = match c as u8 {
            b'a'..=b'z' => c as u8 - b'a',
            b'0'..=b'9' => 26 + c as u8 - b'0',
            _ => 36 + (c % 28) as u8,
        };
        c += 1;
    }
    t
};

/// The two-character pairs ([`char_class`] each) of a word, as indexes
/// into a [`CharPairs`] set.
pub(crate) fn char_pairs(word: &[char]) -> impl Iterator<Item = u16> + '_ {
    word.windows(2)
        .map(|p| (char_class(p[0]) * 64 + char_class(p[1])) as u16)
}

/// Which two-character pairs some token text has, one byte each (1 if
/// so), so a gate adds them up with one read apiece. The last slot,
/// [`NO_PAIR`], is never set.
type CharPairs = Box<[u8; NO_PAIR as usize + 1]>;

/// A pair slot that's never had, for a word with fewer pairs than a
/// [`FuzzyGate`] holds.
const NO_PAIR: u16 = 64 * 64;

/// Whether a text within `distance` edits of a word `len` characters long
/// whose pairs are `pairs` could be among texts with these pairs. An edit
/// changes at most two of the word's pairs, so such a text keeps at least
/// `len - 1 - 2 × distance` of them (the q-gram lemma), every one among
/// the texts'.
fn pairs_could(
    have: &CharPairs,
    pairs: impl Iterator<Item = u16>,
    len: usize,
    distance: usize,
) -> bool {
    let Some(need) = len.checked_sub(1 + 2 * distance).filter(|&n| n > 0) else {
        return true;
    };
    let mut kept = 0;
    for p in pairs {
        if have[usize::from(p)] != 0 {
            kept += 1;
            if kept >= need {
                return true;
            }
        }
    }
    false
}

/// Distinct token texts, compared byte for byte, so two texts whose hashes
/// collide are both kept.
#[derive(Debug, Default)]
struct Vocabulary {
    buf: String,
    words: Vec<Entry>,
    /// The texts past [`CHAIN`] of one hash, hashed anew with a random key.
    crowded: std::collections::HashSet<String>,
}

/// The most texts of one hash compared one by one.
const CHAIN: usize = 8;

#[derive(Debug, Clone, Copy)]
struct Entry {
    start: u32,
    end: u32,
    chars: u32,
    has: u64,
    starts: Starts,
    /// The next entry with the same hash, or [`NONE`]: texts whose hashes
    /// collide are chained, up to [`CHAIN`] of them, so finding one costs
    /// the same however many there are.
    next: u32,
}

const NONE: u32 = u32::MAX;

impl Vocabulary {
    fn text(&self, w: &Entry) -> &str {
        &self.buf[w.start as usize..w.end as usize]
    }

    /// Adds a text, lowercased from ASCII `pieces` or as it is, after
    /// entry `after` of the same hash, and its starts to `starts`.
    fn push(&mut self, text: Piece<'_>, after: u32, starts: &mut Bloom) -> u32 {
        let start = self.buf.len();
        let (chars, has, keys) = match text {
            Piece::Ascii(pieces) => {
                // Pieces of ASCII text, at most a token long between them.
                let mut low = [0u8; MAX_TOKEN_BYTES];
                let mut n = 0;
                for &c in pieces.iter().flat_map(|p| p.iter()) {
                    low[n] = c.to_ascii_lowercase();
                    n += 1;
                }
                let low = &low[..n];
                self.buf
                    .push_str(std::str::from_utf8(low).expect("ASCII text"));
                let keys = add_starts(starts, low.iter().copied());
                let has = low.iter().fold(0, |m, &c| m | char_bit(char::from(c)));
                (n, has, keys)
            }
            Piece::Str(t) => {
                self.buf.push_str(t);
                let keys = if t.is_ascii() {
                    add_starts(starts, t.bytes())
                } else {
                    add_starts_str(starts, t)
                };
                (t.chars().count(), char_set(t), keys)
            }
        };
        let i = self.words.len() as u32;
        self.words.push(Entry {
            start: start as u32,
            end: self.buf.len() as u32,
            chars: chars as u32,
            has,
            starts: keys,
            next: NONE,
        });
        if after != NONE {
            self.words[after as usize].next = i;
        }
        i
    }

    /// Whether `text` was added under the hash whose first entry is `i`, or
    /// else the entry to push it after: [`NONE`] where the chain is full.
    fn find(&self, mut i: u32, text: Piece<'_>) -> Result<(), u32> {
        for n in 1..=CHAIN {
            crate::work::tick(1);
            let w = &self.words[i as usize];
            if text.is(self.text(w)) {
                return Ok(());
            }
            if w.next == NONE {
                if n < CHAIN {
                    return Err(i);
                }
                break;
            }
            i = w.next;
        }
        if self.crowded.contains(&text.owned()) {
            Ok(())
        } else {
            Err(NONE)
        }
    }

    /// Adds `text` under the hash whose first entry is `i`, unless it's
    /// there.
    fn add(&mut self, i: u32, text: Piece<'_>, starts: &mut Bloom) {
        if let Err(after) = self.find(i, text) {
            if after == NONE {
                self.crowded.insert(text.owned());
            }
            self.push(text, after, starts);
        }
    }
}

/// A token text: lowercase ASCII from pieces in any case, or a text
/// already folded.
#[derive(Clone, Copy)]
enum Piece<'a> {
    Ascii(&'a [&'a [u8]]),
    Str(&'a str),
}

impl Piece<'_> {
    /// The text on its own.
    #[cold]
    fn owned(self) -> String {
        match self {
            Piece::Ascii(pieces) => {
                let low = pieces.concat().to_ascii_lowercase();
                String::from_utf8(low).expect("ASCII text")
            }
            Piece::Str(t) => t.to_owned(),
        }
    }

    fn is(self, text: &str) -> bool {
        match self {
            Piece::Str(t) => t == text,
            Piece::Ascii(pieces) => {
                let mut rest = text.as_bytes();
                pieces.iter().all(|p| {
                    let Some((head, tail)) = rest.split_at_checked(p.len()) else {
                        return false;
                    };
                    rest = tail;
                    head.eq_ignore_ascii_case(p)
                }) && rest.is_empty()
            }
        }
    }
}

/// Adds a token's first two, three and four characters, from its
/// lowercase ASCII bytes.
fn add_starts(out: &mut Bloom, text: impl Iterator<Item = u8>) -> Starts {
    let mut keys = [0; 3];
    let mut h = fnv_start() ^ 0x5354_4152_5453;
    for (n, b) in text.take(4).enumerate() {
        h = fnv_byte(h, b);
        if n >= 1 {
            keys[n - 1] = fmix64(h);
            out.insert(keys[n - 1]);
        }
    }
    keys
}

/// [`add_starts`] for any token text, by characters.
fn add_starts_str(out: &mut Bloom, text: &str) -> Starts {
    let mut keys = [0; 3];
    let chars = text.chars().count();
    for n in 2..=chars.min(4) {
        let end = text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
        keys[n - 2] = starts_hash(text[..end].bytes());
        out.insert(keys[n - 2]);
    }
    keys
}

/// [`DocKeys::could_be_near`] on the texts' characters by length.
fn near_in(by_length: &[u64], chars: usize, has: u64, distance: usize) -> bool {
    let lo = chars.saturating_sub(distance);
    (lo..chars + distance + 1).any(|n| {
        by_length
            .get(n)
            .is_some_and(|&u| (has & !u).count_ones() as usize <= distance)
    })
}

/// Which of [`DocKeys::by_start`]'s lists a prefix's [`start_key`] is in:
/// its first two, three or four characters.
fn start_index(prefix: &str) -> usize {
    let n = if prefix.is_ascii() {
        prefix.len()
    } else {
        prefix.chars().count()
    };
    n.clamp(2, 4) - 2
}

/// The vocabulary's texts by the key of their first `n + 2` characters.
fn sorted_starts(v: &Vocabulary, n: usize) -> Vec<(u64, u32)> {
    crate::work::tick(v.words.len());
    let mut s: Vec<(u64, u32)> = Vec::with_capacity(v.words.len());
    s.extend(
        v.words
            .iter()
            .enumerate()
            .filter(|(_, w)| w.chars as usize >= n + 2)
            .map(|(i, w)| (w.starts[n], i as u32)),
    );
    s.sort_unstable();
    s
}

/// [`DocKeys::by_chars`]: the vocabulary's entries in order of length,
/// their [`char_set`]s in the same order, and where each length starts.
#[derive(Debug, Default)]
struct ByChars {
    order: Vec<u32>,
    has: Vec<u64>,
    starts: Vec<u32>,
}

/// Whether `x` has at most `n` bits set: `count_ones() <= n`, by clearing
/// the lowest bit `n` times, which the baseline x86-64 target does in a
/// few instructions where `count_ones` takes a dozen.
#[inline]
fn bits_at_most(mut x: u64, n: usize) -> bool {
    for _ in 0..n {
        x &= x.wrapping_sub(1);
    }
    x == 0
}

/// A text's [`start_key`]s of its first two, three and four characters,
/// 0 where it has fewer.
type Starts = [u64; 3];

/// The key of token `b` at the position after token `a`.
pub(crate) fn pair(a: u64, b: u64) -> u64 {
    fmix64(a.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ b)
}

/// A word's token hashes: the whole word, and its first, second and
/// last parts when it splits.
#[derive(Debug, Default, Clone, Copy)]
struct Word {
    full: u64,
    split: Option<(u64, u64, u64)>,
    /// Its positions: its parts, or 1.
    width: u32,
    /// Its tokens among the NEAR terms, with their positions in it: a run
    /// of [`Scan::near_words`].
    near: (u32, u32),
}

/// The tokens at one position: at most the word or its first part, its
/// whole form, a trailing plus and a join.
#[derive(Debug, Default, Clone, Copy)]
struct Few {
    n: usize,
    v: [u64; 4],
}

impl Few {
    fn one(h: u64) -> Few {
        let mut f = Few::default();
        f.push(h);
        f
    }

    fn push(&mut self, h: u64) {
        self.v[self.n] = h;
        self.n += 1;
    }

    fn get(&self) -> &[u64] {
        &self.v[..self.n]
    }
}

/// Where the scan is in one text (a name, or a path across its
/// segments): the tokens at the last position, at the one before the
/// previous word's last, and the previous word's second part.
#[derive(Debug, Clone, Copy)]
struct At {
    last: Few,
    before: Few,
    second: Option<u64>,
    /// The position the next word takes.
    pos: u32,
    /// Names the rest of it, all but `pos`, for what comes next: two with
    /// the same are alike in all the next word reads. [`UNNAMED`] is none.
    id: u32,
}

/// An [`At`] nothing is remembered after.
const UNNAMED: u32 = 0;
/// The start of a text.
const START: u32 = 1;
/// The most places [`Scan`] names in one torrent: past them, words are
/// scanned as if seen for the first time.
const NAMED: usize = 4096;

impl Default for At {
    fn default() -> At {
        At {
            last: Few::default(),
            before: Few::default(),
            second: None,
            pos: 0,
            id: START,
        }
    }
}

/// A word kept in [`Scan::words`], and where it last came after what: when
/// it comes there again, all it adds is added.
#[derive(Debug, Clone, Copy)]
struct Kept<'a> {
    text: &'a [u8],
    word: Word,
    /// The [`At::id`] it came after, and what stood between ([`gap`]).
    after: (u32, u8),
    /// The [`At::id`] it left then.
    left: u32,
    /// The one it leaves after anything, when it's too long to join the
    /// next word, or [`UNNAMED`] until it's named.
    own: u32,
}

/// Collects a torrent's keys, and every pair of tokens at neighbouring
/// positions (with some pairs that aren't, which only costs a full match
/// now and then). Words repeat across file names, so a small cache of
/// words already split (compared byte for byte, so it can't be fooled)
/// skips splitting them again.
struct Scan<'a> {
    out: IdMap<u32>,
    pairs: Bloom,
    starts: Bloom,
    vocabulary: Vocabulary,
    /// The word cache: a slot's entry in `words`, plus one, or 0. A slot
    /// taken over keeps its entry, so `words` has at most [`SEEN`].
    seen: [u16; SEEN],
    words: Vec<Kept<'a>>,
    /// Each place named so far, by its id.
    places: Vec<At>,
    /// `at` is behind: only its `pos` and `id` are right.
    behind: bool,
    /// Whether places are named; tests compare with it off.
    names: bool,
    at: At,
    near: Option<Nearness>,
    /// The NEAR terms' recent occurrences in the text being scanned.
    recent: Recent,
    /// Words' NEAR terms ([`Word::near`]).
    near_words: Vec<(u64, u32, u32)>,
}

fn pairs(out: &mut Bloom, a: &[u64], b: &[u64]) {
    for x in a {
        for y in b {
            out.insert(pair(*x, *y));
        }
    }
}

impl<'a> Scan<'a> {
    /// The bytes held by what grows with the texts read.
    fn bytes(&self) -> usize {
        const KEY: usize = size_of::<(u64, u32)>();
        let v = &self.vocabulary;
        // A crowded text's own bytes are in `buf` as well.
        let crowded = v.crowded.capacity();
        crate::memory::table(self.out.capacity(), KEY)
            + crate::memory::table(crowded, size_of::<String>())
            + v.buf.capacity() * if crowded == 0 { 1 } else { 2 }
            + v.words.capacity() * size_of::<Entry>()
            + self.words.capacity() * size_of::<Kept>()
            + self.places.capacity() * size_of::<At>()
            + self.near_words.capacity() * size_of::<(u64, u32, u32)>()
            + (self.near.as_ref()).map_or(0, |n| {
                crate::memory::table(n.closest.capacity(), size_of::<(u64, u8)>())
            })
    }

    /// Adds one token of ASCII text, at most [`MAX_TOKEN_BYTES`] long, from
    /// its pieces: its key, and its text and starts when it's new.
    fn token(&mut self, hash: u64, pieces: &[&[u8]]) {
        self.add_text(hash, Piece::Ascii(pieces));
    }

    /// Notes a word's token `h`, `off` positions into it, if it's a NEAR
    /// term.
    fn near_term(&mut self, h: u64, off: u32) {
        if let Some(id) = self.near.as_ref().and_then(|n| n.id(h)) {
            self.near_words.push((h, off, id));
        }
    }

    /// Notes an occurrence of `h` at `pos` for the NEAR terms; `known` is
    /// its term's number when the caller has it.
    fn occur(&mut self, h: u64, pos: u32, known: Option<u32>) {
        if let Some(n) = &mut self.near {
            n.occur(&mut self.recent, h, pos, known);
        }
    }

    /// A token text's key, and its text and starts when it's new.
    fn add_text(&mut self, hash: u64, text: Piece<'_>) {
        use std::collections::hash_map::Entry as Slot;
        match self.out.entry(hash) {
            Slot::Vacant(v) => {
                v.insert(self.vocabulary.push(text, NONE, &mut self.starts));
            }
            // Almost always the same text again; a different one whose
            // hash collides is kept as well.
            Slot::Occupied(o) => {
                self.vocabulary.add(*o.get(), text, &mut self.starts);
            }
        }
    }

    /// Adds the token texts [`tokenize`] produces for `text`, which
    /// continues the text before it at the next position (a path's next
    /// segment) unless [`Scan::at`] was reset.
    fn text(&mut self, text: &'a str) {
        if text.is_ascii() {
            self.ascii(text);
            self.catch_up();
        } else {
            self.other(text);
        }
    }

    /// Brings `at` up to its id.
    #[inline]
    fn catch_up(&mut self) {
        if std::mem::take(&mut self.behind) {
            self.at = At {
                pos: self.at.pos,
                ..self.places[self.at.id as usize]
            };
        }
    }

    /// The id of `at`, new, or [`UNNAMED`] past [`NAMED`].
    fn name(&mut self, at: At) -> u32 {
        if !self.names || self.places.len() >= NAMED {
            return UNNAMED;
        }
        let id = self.places.len() as u32;
        self.places.push(At { id, ..at });
        id
    }

    fn ascii(&mut self, text: &'a str) {
        let b = text.as_bytes();
        let hash = |h: u64, bytes: &[u8]| {
            bytes
                .iter()
                .fold(h, |h, c| fnv_byte(h, c.to_ascii_lowercase()))
        };
        let fits = |len: usize| len > 0 && len <= MAX_TOKEN_BYTES;
        let alnum = |c: u8| ALNUM[c as usize];
        // The previous word, for joins, and its first position.
        let mut prev: Option<(usize, usize, u32)> = None;
        let mut i = 0;
        while i < b.len() {
            if !alnum(b[i]) {
                i += 1;
                continue;
            }
            let s = i;
            while i < b.len() && alnum(b[i]) {
                i += 1;
            }
            let e = i;
            let word = &b[s..e];
            let p = self.at.pos;
            let slot = slot(word);
            let mut kept = usize::from(self.seen[slot]);
            let plain = b.get(e) != Some(&b'+');
            // What stands between it and the previous word, where that
            // could join them.
            let gap = match prev {
                Some((_, pe, _)) if s == pe + 1 => b[pe],
                _ => 0,
            };
            let after = (self.at.id, gap);
            let w = match kept.checked_sub(1).map(|i| &self.words[i]) {
                Some(k) if same(k.text, word) => {
                    if plain && k.after == after && after.0 != UNNAMED {
                        // It came here before: only its NEAR terms and
                        // its positions are new.
                        let w = k.word;
                        self.at.id = k.left;
                        self.at.pos = p + w.width;
                        self.behind = true;
                        for k in w.near.0..w.near.1 {
                            let (h, off, id) = self.near_words[k as usize];
                            self.occur(h, p + off, Some(id));
                        }
                        prev = Some((s, e, p));
                        continue;
                    }
                    k.word
                }
                _ => {
                    // A word is emitted whole when it splits, and as its
                    // one part when it doesn't: its text is a key either
                    // way. Its own pairs are added once.
                    let full = fmix64(hash(fnv_start(), word));
                    let near_from = self.near_words.len() as u32;
                    if fits(word.len()) {
                        self.token(full, &[word]);
                        self.near_term(full, 0);
                    }
                    let mut split = None;
                    let mut width = 1;
                    if word.len() <= MAX_SPLIT_CHARS && cuts(word).next().is_some() {
                        let (mut first, mut second, mut last) = (0, 0, 0);
                        let mut from = 0;
                        for (n, cut) in cuts(word).chain(std::iter::once(word.len())).enumerate() {
                            let h = fmix64(hash(fnv_start(), &word[from..cut]));
                            if fits(cut - from) {
                                self.token(h, &[&word[from..cut]]);
                                self.near_term(h, n as u32);
                            }
                            width = n as u32 + 1;
                            match n {
                                0 => first = h,
                                1 => {
                                    second = h;
                                    self.pairs.insert(pair(full, h));
                                }
                                _ => {}
                            }
                            if n > 0 {
                                self.pairs.insert(pair(last, h));
                            }
                            last = h;
                            from = cut;
                        }
                        split = Some((first, second, last));
                    }
                    let near = (near_from, self.near_words.len() as u32);
                    let w = Word {
                        full,
                        split,
                        width,
                        near,
                    };
                    let new = Kept {
                        text: word,
                        word: w,
                        after: (UNNAMED, 0),
                        left: UNNAMED,
                        own: UNNAMED,
                    };
                    if kept == 0 {
                        self.words.push(new);
                        kept = self.words.len();
                        self.seen[slot] = kept as u16;
                    } else {
                        self.words[kept - 1] = new;
                    }
                    w
                }
            };
            self.catch_up();
            let mut joins_near = false;
            // The word's tokens at its first position: the word or its
            // first part, its whole form, a trailing plus.
            let mut first = Few::one(w.full);
            if let Some((p0, ..)) = w.split {
                first.push(p0);
            }
            // A trailing plus: DD+, C++.
            let mut plus_at = None;
            if b.get(e) == Some(&b'+') {
                let pluses = b[e..].iter().take_while(|&&c| c == b'+').count();
                if pluses <= 2 {
                    let plus = fmix64(hash(hash(fnv_start(), word), &b[e..e + pluses]));
                    if fits(word.len() + pluses) {
                        self.token(plus, &[word, &b[e..e + pluses]]);
                        plus_at = Some(plus);
                    }
                    first.push(plus);
                    if let Some((_, p1, _)) = w.split {
                        self.pairs.insert(pair(plus, p1));
                    }
                }
            }
            // The previous word's last position, then this word's first.
            let mut last = self.at.last;
            pairs(&mut self.pairs, last.get(), first.get());
            // Joined to the previous word by a single '.' or '-': the
            // compound sits at the previous word's first position.
            if let Some((ps, pe, pp)) = prev
                && s == pe + 1
                && matches!(b[pe], b'.' | b'-')
                && pe - ps <= 4
                && word.len() <= 4
                && joins(&b[ps..pe], b[pe], word)
            {
                let joined = fmix64(hash(hash(fnv_start(), &b[ps..pe]), word));
                if fits(pe - ps + word.len()) {
                    self.token(joined, &[&b[ps..pe], word]);
                    self.occur(joined, pp, None);
                    joins_near = self.near.is_some();
                }
                pairs(&mut self.pairs, self.at.before.get(), &[joined]);
                match self.at.second {
                    // The previous word split: its second part follows.
                    Some(p1) => {
                        self.pairs.insert(pair(joined, p1));
                    }
                    // It didn't: its first position was its last.
                    None => {
                        pairs(&mut self.pairs, &[joined], first.get());
                        last.push(joined);
                    }
                }
            }
            // The word's NEAR terms, in position order: the plus sits at
            // its first position.
            if self.near.is_some() {
                let (from, to) = w.near;
                for k in from..to {
                    let (h, off, id) = self.near_words[k as usize];
                    if off > 0
                        && let Some(plus) = plus_at.take()
                    {
                        self.occur(plus, p, None);
                    }
                    self.occur(h, p + off, Some(id));
                }
                if let Some(plus) = plus_at {
                    self.occur(plus, p, None);
                }
            }
            prev = Some((s, e, p));
            self.at = At {
                before: last,
                second: w.split.map(|(_, p1, _)| p1),
                last: match w.split {
                    Some((.., pl)) => Few::one(pl),
                    None => first,
                },
                pos: p + w.width,
                id: UNNAMED,
            };
            // Named for the next word, and remembered for this one.
            if plain && !joins_near {
                let long = word.len() > 4;
                let own = self.words[kept - 1].own;
                let id = if long && own != UNNAMED {
                    own
                } else {
                    self.name(self.at)
                };
                self.at.id = id;
                let k = &mut self.words[kept - 1];
                if long {
                    k.own = id;
                }
                if id != UNNAMED {
                    (k.after, k.left) = (after, id);
                }
            }
        }
    }

    /// Text with other than ASCII, through the tokenizer.
    fn other(&mut self, text: &str) {
        let toks = tokenize(text);
        for t in &toks {
            self.add_text(term_hash(&t.text), Piece::Str(&t.text));
        }
        let mut by_pos: Vec<(usize, u64)> = toks
            .iter()
            .map(|t| (t.position, term_hash(&t.text)))
            .collect();
        by_pos.sort_unstable();
        crate::work::tick(by_pos.len());
        // Runs of tokens at one position, in order.
        let runs: Vec<(usize, &[(usize, u64)])> = by_pos
            .chunk_by(|a, b| a.0 == b.0)
            .map(|run| (run[0].0, run))
            .collect();
        let hashes = |run: &[(usize, u64)]| -> Vec<u64> { run.iter().map(|t| t.1).collect() };
        let Some(&(_, first)) = runs.first() else {
            return;
        };
        // The segment's positions continue the path's. A word with no
        // token (too long) still takes a position, so this may fall short
        // of the tokenizer's position, which only brings occurrences
        // closer: nearness is never missed.
        let base = self.at.pos;
        if self.near.is_some() {
            for &(pos, h) in &by_pos {
                self.occur(h, base + pos as u32, None);
            }
        }
        pairs(&mut self.pairs, self.at.last.get(), &hashes(first));
        for w in runs.windows(2) {
            let ((p, a), (q, b)) = (w[0], w[1]);
            if q == p + 1 {
                crate::work::tick(a.len() * b.len());
                pairs(&mut self.pairs, &hashes(a), &hashes(b));
            }
        }
        // No join reaches across segments, so only the last position
        // carries over; it holds at most a part, its word and a plus.
        let mut last = Few::default();
        let (_, end) = runs[runs.len() - 1];
        for &(_, h) in end.iter().take(4) {
            last.push(h);
        }
        let (end_pos, _) = runs[runs.len() - 1];
        self.at = At {
            last,
            before: self.at.last,
            second: None,
            pos: base + end_pos as u32 + 1,
            id: UNNAMED,
        };
    }
}

/// ASCII letters and digits.
const ALNUM: [bool; 256] = {
    let mut t = [false; 256];
    let mut c = 0;
    while c < 256 {
        t[c] = (c as u8).is_ascii_alphanumeric();
        c += 1;
    }
    t
};

/// Short words compared without a library call.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y)
}

/// A word's slot in the cache: cheap, since a hit compares the bytes.
fn slot(word: &[u8]) -> usize {
    let n = word.len();
    let mix = (n as u64)
        ^ (u64::from(word[0]) << 8)
        ^ (u64::from(word[n / 2]) << 16)
        ^ (u64::from(word[n - 1]) << 24)
        ^ (u64::from(word[n.saturating_sub(2)]) << 32);
    (fmix64(mix) as usize) % SEEN
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Upper,
    Lower,
    Digit,
}

fn class(c: u8) -> Class {
    if c.is_ascii_digit() {
        Class::Digit
    } else if c.is_ascii_uppercase() {
        Class::Upper
    } else {
        Class::Lower
    }
}

/// The tokenizer's part boundaries in an ASCII word: letter/digit edges,
/// camelCase, and before the last capital of a capital run.
fn cuts(word: &[u8]) -> impl Iterator<Item = usize> + '_ {
    (1..word.len()).filter(move |&i| {
        let (a, b) = (class(word[i - 1]), class(word[i]));
        let digit_edge = (a == Class::Digit) != (b == Class::Digit);
        let lower_upper = a == Class::Lower && b == Class::Upper;
        let acronym_end = a == Class::Upper
            && b == Class::Upper
            && word.get(i + 1).is_some_and(|&n| class(n) == Class::Lower);
        digit_edge || lower_upper || acronym_end
    })
}

/// The tokenizer's rule for two words joined by `sep` (5.1, H.264,
/// WEB-DL, 24-96).
fn joins(a: &[u8], sep: u8, b: &[u8]) -> bool {
    let digits = |w: &[u8]| w.len() <= 3 && w.iter().all(u8::is_ascii_digit);
    let letters = |w: &[u8]| w.iter().all(u8::is_ascii_alphabetic);
    match sep {
        b'.' => (digits(a) && digits(b)) || (letters(a) && a.len() <= 2 && digits(b)),
        b'-' => {
            (digits(a) && digits(b))
                || (letters(a) && a.len() <= 4 && (letters(b) || digits(b)) && b.len() <= 4)
        }
        _ => false,
    }
}

/// A set of keys that may answer *yes* for a key it doesn't have, never
/// *no* for one it has: one bit per key, eight bits or more per key.
#[derive(Debug, Default)]
struct KeyFilter {
    bits: Vec<u64>,
}

impl KeyFilter {
    fn of<'a>(keys: impl ExactSizeIterator<Item = &'a u64>) -> KeyFilter {
        let n = (keys.len() * 8).next_power_of_two().clamp(1 << 10, 1 << 22);
        let mut f = KeyFilter {
            bits: vec![0; n / 64],
        };
        for k in keys {
            let i = f.bit(*k);
            f.bits[i / 64] |= 1 << (i % 64);
        }
        f
    }

    /// Keys are mixed hashes, so their high bits are as good as any.
    fn bit(&self, key: u64) -> usize {
        (key >> 32) as usize & (self.bits.len() * 64 - 1)
    }

    fn may_have(&self, key: u64) -> bool {
        let i = self.bit(key);
        self.bits[i / 64] & (1 << (i % 64)) != 0
    }
}

/// The clauses gates read, each kept once.
#[derive(Debug, Default)]
pub(crate) struct Clauses {
    pub(crate) list: Vec<Compiled>,
    /// Each clause's index, by its whole form.
    seen: std::collections::HashMap<String, u32>,
}

impl Clauses {
    /// The index of `c`, added if it's new.
    pub(crate) fn add(&mut self, c: &Compiled) -> u32 {
        let key = format!("{c:?}");
        *self.seen.entry(key).or_insert_with(|| {
            self.list.push(c.clone());
            self.list.len() as u32 - 1
        })
    }
}

/// The distinct gates of a rule set, by number.
#[derive(Debug)]
struct Gates {
    list: Vec<Gate>,
    seen: std::collections::HashMap<Gate, u32>,
}

/// [`Gate::None`]'s number.
const NO_GATE: u32 = 0;

impl Default for Gates {
    fn default() -> Gates {
        Gates {
            list: vec![Gate::None],
            seen: [(Gate::None, NO_GATE)].into(),
        }
    }
}

impl Gates {
    /// The number of `g`, added if it's new.
    fn add(&mut self, g: Gate) -> u32 {
        *self.seen.entry(g).or_insert_with(|| {
            self.list.push(g);
            self.list.len() as u32 - 1
        })
    }
}

/// Texts' lengths [`FuzzyGate`] reads, longer ones together at the last.
const LENGTHS: usize = 72;

/// A fuzzy word's gate laid out to check many in a row: its rule, its
/// characters ([`char_set`]), length and distance, and its first eight
/// character pairs. An edit changes at most two of any of its pairs, so
/// of those eight at least `8 - 2 × distance` stay. For distances of one
/// and two (all a fuzzy word has); a word longer than the table reads as
/// its last length, which only lets more through.
#[derive(Debug, Clone, Copy)]
struct FuzzyGate {
    has: u64,
    pairs: [u16; 8],
    rule: u32,
    chars: u8,
    distance: u8,
    npairs: u8,
}

impl FuzzyGate {
    fn new(rule: u32, word: &[char], has: u64, distance: u8) -> FuzzyGate {
        let mut pairs = [NO_PAIR; 8];
        let mut npairs = 0;
        for (slot, p) in pairs.iter_mut().zip(char_pairs(word)) {
            *slot = p;
            npairs += 1;
        }
        FuzzyGate {
            has,
            pairs,
            rule,
            chars: word.len().min(LENGTHS - 1) as u8,
            distance,
            npairs,
        }
    }

    /// [`DocKeys::could_be_near`], loosened to the characters of all the
    /// lengths within the distance together (`windows[d - 1]`), and without
    /// branching on the answers: whether each passes is close to a coin
    /// toss.
    #[inline]
    fn could(&self, windows: &[[u64; LENGTHS]; 2], have: &CharPairs) -> bool {
        let d = usize::from(self.distance);
        let missing = self.has & !windows[d - 1][usize::from(self.chars)];
        // At most d of the word's characters missing (d is 1 or 2).
        let one = missing & missing.wrapping_sub(1);
        let two = one & one.wrapping_sub(1);
        let near = if d == 1 { one == 0 } else { two == 0 };
        let kept: usize = self
            .pairs
            .iter()
            .map(|&p| usize::from(have[usize::from(p)]))
            .sum();
        near & (kept + 2 * d >= usize::from(self.npairs))
    }
}

/// [`DocKeys::length_windows`] from the characters of the texts of each
/// length (`by`): for each length `n`, the characters of the lengths
/// `n - 1..=n + 1` (`[0]`) and `n - 2..=n + 2` (`[1]`), within the table.
/// The wider window is the narrow one either side of `n`.
fn windows_of(by: &[u64; LENGTHS]) -> [[u64; LENGTHS]; 2] {
    let last = LENGTHS - 1;
    let mut w = [[0u64; LENGTHS]; 2];
    for n in 0..LENGTHS {
        w[0][n] = by[n.saturating_sub(1)] | by[n] | by[(n + 1).min(last)];
    }
    for n in 0..LENGTHS {
        w[1][n] = w[0][n.saturating_sub(1)] | w[0][(n + 1).min(last)];
    }
    w
}

/// Your rules, indexed by what they need. Rebuilt whenever the list is
/// changed (any mutable access), so it never goes stale.
#[derive(Debug, Clone, Default)]
pub struct RuleList {
    rules: Vec<UserRule>,
    index: std::sync::Arc<std::sync::OnceLock<RuleIndex>>,
}

#[derive(Debug, Default)]
struct RuleIndex {
    /// Rules nothing narrows, by position, with their gates' numbers in
    /// [`RuleIndex::gates`].
    always: Vec<(u32, u32)>,
    /// Of those, the fuzzy words' gates laid out to check in a row: the
    /// rule, the word's length, distance and characters.
    always_fuzzy: Vec<FuzzyGate>,
    /// And the prefixes', by start key: the key, which of the
    /// vocabulary's start lists it's in, the rule and the prefix.
    always_prefix: Vec<(u64, usize, u32, Box<str>)>,
    by_key: IdMap<Vec<(u32, u32)>>,
    /// Each distinct gate once, [`Gate::None`] first: rules share gates
    /// (`-sample`, `size:>3TB`, `type:software`), and a gate's answer is
    /// the same for every rule that has it, so each is answered once a
    /// torrent.
    gates: Gates,
    /// One bit per key of [`RuleIndex::by_key`], so most of a torrent's
    /// texts, which no rule names, skip the map: it fits a small cache,
    /// and the map of 10,000 rules doesn't.
    filter: KeyFilter,
    /// Each rule's query and `unless`, compiled.
    compiled: Vec<(Compiled, Option<Compiled>)>,
    /// The clauses gates read ([`Gate::Lacks`] and the like), each once.
    clauses: Clauses,
    /// The rules' NEAR terms, whose nearness a torrent's scan records.
    near: Option<std::sync::Arc<NearTerms>>,
    /// Which rules' query or `unless` reads tags ([`Compiled::reads_tags`]),
    /// by position.
    reads_tags: Vec<bool>,
}

impl RuleList {
    fn index(&self) -> &RuleIndex {
        self.index.get_or_init(|| {
            let mut ix = RuleIndex::default();
            for (i, r) in self.rules.iter().enumerate() {
                let query = compile(&r.query);
                let g = gate(&query, &mut ix.clauses);
                let unless = r.unless.as_ref().map(compile);
                ix.reads_tags
                    .push(query.reads_tags() || unless.as_ref().is_some_and(Compiled::reads_tags));
                ix.compiled.push((query, unless));
                let i = i as u32;
                // A switch changes the list, which builds the index again,
                // so rules switched off are simply left out.
                if !r.enabled {
                    continue;
                }
                match need(&r.query) {
                    Need::Always => match (g, g.clause().map(|c| &ix.clauses.list[c as usize])) {
                        (
                            Gate::Fuzzy(_),
                            Some(Compiled::Fuzzy {
                                word: Spelled { chars, has },
                                distance,
                                ..
                            }),
                        ) if (1..=2).contains(distance) => ix
                            .always_fuzzy
                            .push(FuzzyGate::new(i, chars, *has, *distance)),
                        (
                            Gate::Prefix(_),
                            Some(Compiled::Prefix {
                                start: Some(k),
                                prefix,
                                ..
                            }),
                        ) => ix
                            .always_prefix
                            .push((*k, start_index(prefix), i, prefix.clone())),
                        _ => {
                            let g = ix.gates.add(g);
                            ix.always.push((i, g));
                        }
                    },
                    Need::Never => {}
                    Need::Any(keys) => {
                        let g = ix.gates.add(g);
                        for k in keys {
                            let v = ix.by_key.entry(k).or_default();
                            if v.last().is_none_or(|l| l.0 != i) {
                                v.push((i, g));
                            }
                        }
                    }
                }
            }
            ix.always_prefix.sort_unstable_by_key(|e| (e.0, e.1));
            ix.filter = KeyFilter::of(ix.by_key.keys());
            ix.near = NearTerms::of(ix.compiled.iter().map(|(q, _)| q)).map(std::sync::Arc::new);
            ix
        })
    }

    /// The rules' NEAR terms ([`NearTerms`]), if any rule has a NEAR.
    pub(crate) fn near_terms(&self) -> Option<&std::sync::Arc<NearTerms>> {
        self.index().near.as_ref()
    }

    /// Whether rule `i`'s query or `unless` reads tags.
    pub(crate) fn reads_tags(&self, i: u32) -> bool {
        self.index().reads_tags[i as usize]
    }

    /// Rule `i`'s query and `unless`, compiled.
    pub(crate) fn compiled(&self, i: u32) -> (&Compiled, Option<&Compiled>) {
        let (q, u) = &self.index().compiled[i as usize];
        (q, u.as_ref())
    }

    /// The positions of the switched-on rules that could match a torrent
    /// with these keys and passing `gates`, in order.
    pub(crate) fn candidates(
        &self,
        keys: &DocKeys,
        tags: Tags<'_, '_>,
        gates: impl Fn(Gate, &[Compiled]) -> bool,
    ) -> Vec<u32> {
        let ix = self.index();
        // Marked by position, then read in order.
        let mut marks = vec![0u64; self.rules.len().div_ceil(64)];
        // Fuzzy words nothing narrows, by their bounds alone. Whether each
        // passes is close to a coin toss, so the tests are all taken and
        // combined without branching on them.
        if !ix.always_fuzzy.is_empty() {
            let windows = keys.length_windows();
            let have = keys.char_pairs();
            for g in &ix.always_fuzzy {
                let pass = g.could(windows, have);
                marks[g.rule as usize / 64] |= u64::from(pass) << (g.rule % 64);
            }
        }
        // Each gate's answer: unknown, no or yes. [`Gate::None`] is yes.
        let mut memo = vec![0u8; ix.gates.list.len()];
        memo[NO_GATE as usize] = 2;
        let mut mark = |&(i, g): &(u32, u32)| {
            let m = &mut memo[g as usize];
            if *m == 0 {
                *m = 1 + u8::from(gates(ix.gates.list[g as usize], &ix.clauses.list));
            }
            if *m == 2 {
                marks[i as usize / 64] |= 1 << (i % 64);
            }
        };
        ix.always.iter().for_each(&mut mark);
        // Prefixes sharing a start key share its lookup.
        for run in ix.always_prefix.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            let (key, n, ..) = run[0];
            if !keys.could_start(key) {
                continue;
            }
            for (_, _, i, prefix) in run {
                if !prefix.is_empty()
                    && keys
                        .texts_starting(n, key)
                        .any(|t| t.starts_with(&**prefix))
                {
                    mark(&(*i, NO_GATE));
                }
            }
        }
        if !ix.by_key.is_empty() {
            for k in keys.text.keys().chain(tags()) {
                if !ix.filter.may_have(*k) {
                    continue;
                }
                if let Some(rules) = ix.by_key.get(k) {
                    rules.iter().for_each(&mut mark);
                }
            }
        }
        let mut at = Vec::with_capacity(64);
        for (w, mut bits) in marks.into_iter().enumerate() {
            while bits != 0 {
                at.push(w as u32 * 64 + bits.trailing_zeros());
                bits &= bits - 1;
            }
        }
        at
    }
}

impl RuleList {
    /// [`RuleList::candidates`] for two readings of one torrent that differ
    /// only in their tags (`tags.0` and `tags.1`, the Adult reading's): the
    /// text's keys are walked once, and every gate but a tag gate is
    /// answered once for both, as `gates` answers it. Each list is what
    /// [`RuleList::candidates`] returns with that reading's tags.
    pub(crate) fn candidates_pair(
        &self,
        keys: &DocKeys,
        tags: (&IdSet, &IdSet),
        gates: impl Fn(Gate, &[Compiled]) -> bool,
    ) -> (Vec<u32>, Vec<u32>) {
        let ix = self.index();
        let words = self.rules.len().div_ceil(64);
        // Marked for both readings, then for each alone: through a tag
        // gate, or a tag one reading has.
        let mut both = vec![0u64; words];
        let mut own = [vec![0u64; words], vec![0u64; words]];
        if !ix.always_fuzzy.is_empty() {
            let windows = keys.length_windows();
            let have = keys.char_pairs();
            for g in &ix.always_fuzzy {
                let pass = g.could(windows, have);
                both[g.rule as usize / 64] |= u64::from(pass) << (g.rule % 64);
            }
        }
        // Each gate's answer, as [`RuleList::candidates`] keeps it
        // (unknown, no or yes), or that it's a tag gate, which each
        // reading answers from its own tags.
        const TAG: u8 = 3;
        let mut memo = vec![0u8; ix.gates.list.len()];
        memo[NO_GATE as usize] = 2;
        // Marks rule `i` for the readings in `sides` (a bit each) whose
        // answer to its gate is yes. Any gate but a tag gate reads the
        // same in both. A macro, so the hot loops keep it inline.
        macro_rules! mark {
            ($i:expr, $g:expr, $sides:expr) => {{
                let (i, g, sides): (u32, u32, u8) = ($i, $g, $sides);
                let m = &mut memo[g as usize];
                if *m == 0 {
                    *m = match ix.gates.list[g as usize] {
                        Gate::Tag(_) => TAG,
                        gate => 1 + u8::from(gates(gate, &ix.clauses.list)),
                    };
                }
                let (w, bit) = (i as usize / 64, 1u64 << (i % 64));
                match (*m, sides) {
                    (2, 3) => both[w] |= bit,
                    (2, s) => own[usize::from(s - 1)][w] |= bit,
                    (TAG, s) => {
                        let Gate::Tag(k) = ix.gates.list[g as usize] else {
                            unreachable!("a tag gate")
                        };
                        if s & 1 != 0 && tags.0.contains(&k) {
                            own[0][w] |= bit;
                        }
                        if s & 2 != 0 && tags.1.contains(&k) {
                            own[1][w] |= bit;
                        }
                    }
                    _ => {}
                }
            }};
        }
        for &(i, g) in &ix.always {
            mark!(i, g, 3);
        }
        for run in ix.always_prefix.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            let (key, n, ..) = run[0];
            if !keys.could_start(key) {
                continue;
            }
            for (_, _, i, prefix) in run {
                if !prefix.is_empty()
                    && keys
                        .texts_starting(n, key)
                        .any(|t| t.starts_with(&**prefix))
                {
                    mark!(*i, NO_GATE, 3);
                }
            }
        }
        if !ix.by_key.is_empty() {
            // The text's keys and the tags both readings have, then the
            // tags only one has.
            let walk = keys
                .text
                .keys()
                .map(|k| (k, 3))
                .chain(
                    tags.0
                        .iter()
                        .map(|k| (k, if tags.1.contains(k) { 3 } else { 1 })),
                )
                .chain(
                    tags.1
                        .iter()
                        .filter(|k| !tags.0.contains(*k))
                        .map(|k| (k, 2)),
                );
            for (k, sides) in walk {
                if !ix.filter.may_have(*k) {
                    continue;
                }
                if let Some(rules) = ix.by_key.get(k) {
                    for &(i, g) in rules {
                        mark!(i, g, sides);
                    }
                }
            }
        }
        let [a, b] = own.map(|own| {
            let mut at = Vec::with_capacity(64);
            for (w, (mut bits, shared)) in own.into_iter().zip(&both).enumerate() {
                bits |= shared;
                while bits != 0 {
                    at.push(w as u32 * 64 + bits.trailing_zeros());
                    bits &= bits - 1;
                }
            }
            at
        });
        (a, b)
    }
}

impl From<Vec<UserRule>> for RuleList {
    fn from(rules: Vec<UserRule>) -> RuleList {
        RuleList {
            rules,
            index: Default::default(),
        }
    }
}

impl std::ops::Deref for RuleList {
    type Target = Vec<UserRule>;

    fn deref(&self) -> &Vec<UserRule> {
        &self.rules
    }
}

impl std::ops::DerefMut for RuleList {
    fn deref_mut(&mut self) -> &mut Vec<UserRule> {
        self.index = Default::default();
        &mut self.rules
    }
}

impl FromIterator<UserRule> for RuleList {
    fn from_iter<I: IntoIterator<Item = UserRule>>(iter: I) -> RuleList {
        RuleList::from(iter.into_iter().collect::<Vec<_>>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_search::parse;
    use proptest::prelude::*;

    fn tokenizer_keys(text: &str) -> IdSet {
        tokenize(text)
            .into_iter()
            .map(|t| term_hash(&t.text))
            .collect()
    }

    fn scan_keys(text: &str) -> IdSet {
        DocKeys::new(text, &[]).text.keys().copied().collect()
    }

    proptest! {
        /// Remembering what each word came after gives the same keys as
        /// scanning every word anew: over names that repeat words, joins,
        /// pluses and folders, with NEAR terms and without.
        #[test]
        fn remembered_words_add_the_same_keys(
            texts in prop::collection::vec(
                prop::collection::vec((
                    prop::sample::select(vec![
                        "Show", "Garden", "the", "5", "1", "H", "264", "WEB", "DL", "DD", "C",
                        "S01E02", "S01E03", "1080p", "ab12cd", "é", "日本",
                    ]),
                    prop::sample::select(vec![".", "-", " ", " - ", "+", "++.", "..", "_"]),
                ), 0..9),
                1..12,
            ),
            dirs in prop::collection::vec(0usize..3, 12),
            terms in prop::collection::vec(prop::sample::select(vec![
                "show", "the", "264", "h264", "51", "web", "dl", "dd+", "s01e02", "02",
            ]), 0..6),
        ) {
            let texts: Vec<String> = texts
                .iter()
                .map(|t| t.iter().map(|(w, s)| format!("{w}{s}")).collect())
                .collect();
            let files: Vec<FileInfo> = texts
                .iter()
                .zip(&dirs)
                .map(|(t, d)| {
                    let mut path = vec!["Show.S01".to_owned(), "the.Garden-5".into()];
                    path.truncate(*d);
                    path.push(t.clone());
                    FileInfo::new(path, 1)
                })
                .collect();
            let mut near = NearTerms { window: MAX_WINDOW, ..NearTerms::default() };
            for (i, a) in terms.iter().enumerate() {
                near.terms.insert(term_hash(a), i as u32);
                for b in &terms {
                    near.pairs.insert(both(term_hash(a), term_hash(b)));
                }
            }
            let near = (!terms.is_empty()).then(|| std::sync::Arc::new(near));
            let [on, off] = [true, false]
                .map(|names| DocKeys::scanned(&texts[0], &files, near.as_ref(), names));
            prop_assert_eq!(&on.text, &off.text);
            prop_assert_eq!(&on.pairs.bits, &off.pairs.bits);
            prop_assert_eq!(&on.starts.bits, &off.starts.bits);
            prop_assert_eq!(&on.vocabulary.buf, &off.vocabulary.buf);
            let closest = |k: &DocKeys| k.near.as_ref().map(|n| (n.closest.clone(), n.overflow));
            prop_assert_eq!(closest(&on), closest(&off));
        }

        /// The windows read from the narrow ones are those folded from
        /// each length's characters, as they were before X-filter-perf-1105.
        #[test]
        fn windows_are_the_folds(by in prop::collection::vec(any::<u64>(), LENGTHS)) {
            let all: [u64; LENGTHS] = by.try_into().unwrap();
            let w = windows_of(&all);
            for (d, window) in w.iter().enumerate() {
                for (n, &got) in window.iter().enumerate() {
                    let lo = n.saturating_sub(d + 1);
                    let hi = (n + d + 2).min(LENGTHS);
                    prop_assert_eq!(got, all[lo..hi].iter().fold(0, |u, &x| u | x));
                }
            }
        }

        /// Clearing the lowest bit `n` times leaves nothing exactly when
        /// at most `n` bits are set.
        #[test]
        fn bits_at_most_counts(x in any::<u64>(), n in 0usize..70) {
            prop_assert_eq!(bits_at_most(x, n), x.count_ones() as usize <= n);
        }

        /// The byte scan produces exactly the tokenizer's token texts.
        #[test]
        fn ascii_keys_are_the_tokenizers(text in "[ -~]{0,120}") {
            prop_assert_eq!(scan_keys(&text), tokenizer_keys(&text));
        }

        #[test]
        fn release_like_keys_are_the_tokenizers(
            parts in prop::collection::vec("[A-Za-z]{1,6}|[0-9]{1,4}|[A-Z][a-z]{1,5}|x26[45]|DD\\+|5\\.1|WEB-DL|[a-z]{1,3}[A-Z]{2,4}[a-z]{1,3}", 1..12),
            seps in prop::collection::vec("[ ._\\-+()\\[\\]]{1,2}", 12),
        ) {
            let mut text = String::new();
            for (i, p) in parts.iter().enumerate() {
                text.push_str(p);
                text.push_str(&seps[i]);
            }
            prop_assert_eq!(scan_keys(&text), tokenizer_keys(&text));
        }

        /// Every pair of tokens at neighbouring positions, in the name and
        /// in each whole path, is among the scanned pairs, and every
        /// token's start among the starts, whatever the text and however
        /// files share folders.
        #[test]
        fn pairs_cover_the_tokenizers(
            name in "\\PC{0,60}|[ -~]{0,80}",
            segs in prop::collection::vec(
                "[A-Za-z]{1,6}([._\\- +]{1,2}[A-Za-z0-9+]{1,6}){0,5}|[0-9]{1,3}[.\\-][0-9]{1,3}|\\PC{0,12}|[a-zA-Z0-9.+-]{0,30}",
                1..6,
            ),
            layout in prop::collection::vec((0usize..6, 0usize..6, 0usize..7), 0..10),
        ) {
            // Files built from the segments, often sharing folders.
            let files: Vec<FileInfo> = layout
                .iter()
                .map(|&(a, b, depth)| {
                    let mut path: Vec<String> =
                        (0..depth).map(|d| segs[(a + d) % segs.len()].clone()).collect();
                    path.push(segs[b % segs.len()].clone());
                    FileInfo::new(path, 1)
                })
                .collect();
            let keys = DocKeys::new(&name, &files);
            let texts = std::iter::once(name.clone())
                .chain(files.iter().map(|f| f.path.join("/")));
            // The vocabulary is exactly the token texts, each once.
            let all: std::collections::BTreeSet<String> = texts
                .clone()
                .flat_map(|t| tokenize(&t).into_iter().map(|t| t.text))
                .collect();
            let vocabulary: Vec<&str> = keys.vocabulary().collect();
            prop_assert_eq!(vocabulary.len(), all.len());
            prop_assert!(vocabulary.iter().all(|t| all.contains(*t)));
            for w in &keys.vocabulary.words {
                let t = keys.vocabulary.text(w);
                prop_assert_eq!(w.chars as usize, t.chars().count());
                prop_assert_eq!(w.has, char_set(t));
            }
            for text in texts {
                let toks = tokenize(&text);
                // Every token's start, for prefixes.
                for t in &toks {
                    for n in 2..=t.text.chars().count() {
                        let start: String = t.text.chars().take(n).collect();
                        if let Some(k) = start_key(&start) {
                            prop_assert!(keys.could_start(k), "{:?} of {:?} in {:?}", start, t.text, text);
                        }
                    }
                }
                for a in &toks {
                    for b in toks.iter().filter(|b| b.position == a.position + 1) {
                        prop_assert!(
                            keys.could_follow(term_hash(&a.text), term_hash(&b.text)),
                            "{:?} then {:?} in {:?}", a.text, b.text, text
                        );
                    }
                }
            }
        }

        /// Every two tokens of a text within the window, by the tokenizer's
        /// positions, are recorded at most that far apart: camelCase and
        /// acronym joins (`xYz-dl`, `eAC-3`), pluses, digits and shared
        /// folders included.
        #[test]
        fn nearness_covers_the_tokenizers(
            name in "([a-zA-Z]{1,4}|[A-Z]{2}[a-z]|[0-9]{1,3}|eAC|xYz|aBcD|DD|5)([ .\\-_+]{1,2}([a-zA-Z]{1,4}|[0-9]{1,3}|aBcD|xYz)){0,10}|\\PC{0,20}",
            segs in prop::collection::vec("([a-zA-Z]{1,4}|[0-9]{1,2}|aBcD|xYz)([ .\\-+]{1,2}([a-zA-Z]{1,4}|[0-9]{1,2}|eAC)){0,6}", 1..4),
            layout in prop::collection::vec((0usize..4, 0usize..4, 0usize..3), 0..5),
        ) {
            let files: Vec<FileInfo> = layout
                .iter()
                .map(|&(a, b, depth)| {
                    let mut path: Vec<String> =
                        (0..depth).map(|d| segs[(a + d) % segs.len()].clone()).collect();
                    path.push(segs[b % segs.len()].clone());
                    FileInfo::new(path, 1)
                })
                .collect();
            let texts: Vec<String> = std::iter::once(name.clone())
                .chain(files.iter().map(|f| f.path.join("/")))
                .collect();
            // Every token a NEAR term, every pair asked.
            let mut near = NearTerms { window: MAX_WINDOW, ..NearTerms::default() };
            for t in &texts {
                let toks = tokenize(t);
                for a in &toks {
                    for b in &toks {
                        near.ask(term_hash(&a.text), term_hash(&b.text));
                    }
                }
            }
            near.seal();
            let near = std::sync::Arc::new(near);
            let keys = DocKeys::with_near(&name, &files, Some(&near));
            let n = keys.nearness().unwrap();
            for t in &texts {
                let toks = tokenize(t);
                for a in &toks {
                    for b in &toks {
                        let d = a.position.abs_diff(b.position) as u32;
                        if d <= MAX_WINDOW {
                            prop_assert!(
                                n.within(term_hash(&a.text), term_hash(&b.text), d),
                                "{:?}@{} and {:?}@{} in {:?}", a.text, a.position, b.text, b.position, t
                            );
                        }
                    }
                }
            }
        }

        /// The fuzzy gate, laid out or not, never turns away a fuzzy word
        /// the full match finds: one or two edits of a text there, of
        /// any length.
        #[test]
        fn fuzzy_gates_never_turn_a_match_away(
            name in "([a-z0-9]{1,9}[ .]){1,12}",
            word in "[a-z0-9]{1,10}",
            edits in prop::collection::vec((0usize..3, 0usize..12, "[a-z0-9]"), 0..3),
            take in 0usize..12,
        ) {
            // Often a word within a few edits of one the name has.
            let mut word: Vec<char> = word.chars().collect();
            if let Some(t) = name.split([' ', '.']).filter(|t| !t.is_empty()).nth(take) {
                word = t.chars().collect();
                for (kind, at, c) in &edits {
                    let c = c.chars().next().unwrap();
                    let at = *at % (word.len() + 1);
                    match kind {
                        0 if at < word.len() => word[at] = c,
                        1 => word.insert(at, c),
                        _ if at < word.len() && word.len() > 1 => {
                            word.remove(at);
                        }
                        _ => {}
                    }
                }
            }
            let text: String = word.iter().collect();
            let keys = DocKeys::new(&name, &[]);
            for distance in [1u8, 2] {
                let found = keys
                    .vocabulary()
                    .any(|t| crate::matcher::edit_distance_of(t, &word) <= usize::from(distance));
                let has = char_set(&text);
                if found {
                    prop_assert!(keys.could_be_near(&word, has, usize::from(distance)), "{text} in {name}");
                    let g = FuzzyGate::new(0, &word, has, distance);
                    prop_assert!(g.could(keys.length_windows(), keys.char_pairs()), "laid out: {text} in {name}");
                }
            }
        }

        /// Any text: a rule the full match accepts is never skipped.
        #[test]
        fn needs_are_necessary(
            name in "\\PC{0,60}",
            word in "[a-zA-Z0-9]{1,8}|\\PC{1,6}",
        ) {
            let item = crate::core::Item {
                hashes: &[[0; 20]],
                name: &name,
                files: &[],
                content_type: lodestar_classify::ContentType::Other,
            };
            let keys = DocKeys::new(&name, &[]);
            for q in [word.clone(), format!("\"{word} x\""), format!("{word} NEAR/2 x")] {
                let Ok(node) = parse(&q) else { continue };
                let full = crate::matcher::Doc::new(&item, None).eval_full(&node);
                if full {
                    prop_assert!(keys.admits(&need(&node), &IdSet::default()), "{q:?} on {name:?}");
                }
            }
        }
    }

    /// A word met again after the same one is read anew where what stands
    /// between them differs: only some of it joins the two.
    #[test]
    fn a_remembered_word_is_joined_by_what_stands_before_it() {
        for (first, then) in [("H 264", "H.264"), ("H.264", "H 264")] {
            let files = [FileInfo::new(vec![then.into()], 1)];
            let k = DocKeys::scanned(first, &files, None, true);
            assert!(k.text.contains_key(&term_hash("h264")), "{first}, {then}");
        }
        let files = [FileInfo::new(vec!["H 264".into()], 1)];
        let k = DocKeys::scanned("H 264", &files, None, true);
        assert!(!k.text.contains_key(&term_hash("h264")));
    }

    #[test]
    fn needs() {
        let n = |q: &str| need(&parse(q).unwrap());
        let k = |t: &str| term_hash(t);
        assert_eq!(n("matrix"), Need::Any(vec![k("matrix")]));
        // A compound query word: its whole form, or one of its parts.
        assert_eq!(n("x264"), Need::Any(vec![k("x264"), k("264")]));
        // A phrase or AND by its rarest word.
        assert_eq!(n("\"the matrix\""), Need::Any(vec![k("matrix")]));
        assert_eq!(n("1080p cam"), Need::Any(vec![k("cam")]));
        assert_eq!(n("cam 1080p"), Need::Any(vec![k("cam")]));
        assert_eq!(n("mkv NEAR/2 matrix"), Need::Any(vec![k("matrix")]));
        // A NEAR word of several tokens is needed as a word is.
        assert_eq!(n("1080p NEAR/2 matrix"), Need::Any(vec![k("matrix")]));
        assert_eq!(n("bluray NEAR/2 web-dl"), Need::Any(vec![k("bluray")]));
        assert_eq!(n("1080p NEAR/2 x264"), Need::Any(vec![k("1080p"), k("p")]));
        assert_eq!(n("1080p NEAR/2 \"++\""), Need::Never);
        assert_eq!(n("matrix size:>1GB"), Need::Any(vec![k("matrix")]));
        assert_eq!(n("cam | ts"), Need::Any(vec![k("cam"), k("ts")]));
        assert_eq!(n("cam | size:>1GB"), Need::Always);
        assert_eq!(n("-cam"), Need::Always);
        assert_eq!(n("mat*"), Need::Always);
        assert_eq!(n("title:matrix"), Need::Always);
        assert_eq!(
            n("file:(path:matrix ext:mkv)"),
            Need::Any(vec![k("matrix")])
        );
        assert_eq!(n("group:grp"), Need::Any(vec![tag_key("group:grp")]));
        assert_eq!(n("ext:exe"), Need::Always);
    }

    /// A long name with other than ASCII goes through the tokenizer, and
    /// its pairs are read position by position, in proportion to its
    /// length (§6): four times the name, four times the steps.
    #[test]
    fn hostile_other_text_costs_in_proportion() {
        let name = |n: usize| "Ünï cödé 16yo ".repeat(n);
        let steps = |n: usize| crate::work::counted(|| DocKeys::new(&name(n), &[])).1;
        let (small, big) = (steps(500), steps(2_000));
        assert!(
            big <= 5 * small,
            "{small} steps, then {big} on four times the name"
        );
        // Pairs still cover every neighbour.
        let keys = DocKeys::new(&name(3), &[]);
        let toks = tokenize(&name(3));
        for a in &toks {
            for b in toks.iter().filter(|b| b.position == a.position + 1) {
                assert!(keys.could_follow(term_hash(&a.text), term_hash(&b.text)));
            }
        }
    }

    /// Past [`MATRIX_TERMS`] terms the pairs asked are read from their
    /// set, not a matrix, with the same answers.
    #[test]
    fn many_near_terms_read_their_pairs() {
        // Letters only, so each word is one token at one position.
        let letter = |n: usize| char::from(b'a' + (n % 26) as u8);
        let words: Vec<String> = (0..MATRIX_TERMS + 10)
            .map(|i| format!("q{}{}", letter(i / 26), letter(i)))
            .collect();
        let mut near = NearTerms {
            window: 2,
            ..NearTerms::default()
        };
        for w in words.windows(2) {
            near.ask(term_hash(&w[0]), term_hash(&w[1]));
        }
        near.seal();
        assert!(near.matrix.is_empty());
        let name = words.join(" ");
        let near = std::sync::Arc::new(near);
        let keys = DocKeys::with_near(&name, &[], Some(&near));
        let n = keys.nearness().unwrap();
        let h = |i: usize| term_hash(&words[i]);
        assert!(n.within(h(5), h(6), 1));
        assert!(n.within(h(6), h(5), 1));
        assert!(!n.within(h(5), h(6), 0));
        // Not asked: may be anywhere.
        assert!(n.within(h(5), h(9), 0));
    }

    #[test]
    fn ascii_classes_are_the_characters_classes() {
        for c in 0u8..128 {
            assert_eq!(
                u32::from(ASCII_CLASS[usize::from(c)]),
                char_class(char::from(c))
            );
        }
    }

    /// Building a torrent's keys takes steps in proportion to its words:
    /// twice the words, twice the steps, for words that are
    /// all different and for texts that share one hash. Each text is kept
    /// once.
    #[test]
    fn steps_grow_with_the_words() {
        let files = |n: usize| -> Vec<FileInfo> {
            (0..n)
                .map(|i| FileInfo::new(vec![format!("garden{i} river{i}x tree-{i}")], 1))
                .collect()
        };
        let distinct = |n: usize| {
            let files = files(n);
            crate::work::counted(|| DocKeys::new("", &files)).1
        };
        let alike = |n: usize| {
            let mut v = Vocabulary::default();
            let mut starts = Bloom::for_text(0);
            let first = v.push(Piece::Str("first"), NONE, &mut starts);
            let steps = crate::work::counted(|| {
                for _ in 0..2 {
                    for i in 0..n {
                        let text = format!("word{i}");
                        v.add(first, Piece::Str(&text), &mut starts);
                    }
                }
            })
            .1;
            assert_eq!(v.words.len(), n + 1);
            steps
        };
        let shapes: [(&str, &dyn Fn(usize) -> u64); 2] =
            [("distinct", &distinct), ("alike", &alike)];
        for (what, steps) in shapes {
            for n in [200, 800] {
                let (one, two) = (steps(n), steps(2 * n));
                assert!(two <= one * 21 / 10 + 10, "{what}: {n}: {one}, {two}");
            }
        }
        assert!(alike(800) > 0);
    }

    /// Texts whose hashes collide are chained, each kept and found by
    /// its bytes, in any case.
    #[test]
    fn colliding_texts_are_chained() {
        let mut v = Vocabulary::default();
        let mut starts = Bloom::for_text(0);
        let a = v.push(Piece::Str("alpha"), NONE, &mut starts);
        assert_eq!(v.find(a, Piece::Ascii(&[b"ALPHA"])), Ok(()));
        assert_eq!(v.find(a, Piece::Ascii(&[b"AL", b"pha"])), Ok(()));
        assert_eq!(v.find(a, Piece::Ascii(&[b"alph"])), Err(a));
        assert_eq!(v.find(a, Piece::Ascii(&[b"alphas"])), Err(a));
        // As if "beta" had alpha's hash.
        let b = v.push(Piece::Ascii(&[b"BETA"]), a, &mut starts);
        assert_eq!(v.find(a, Piece::Str("beta")), Ok(()));
        assert_eq!(v.find(a, Piece::Str("gamma")), Err(b));
        assert_eq!(v.text(&v.words[b as usize]), "beta");
        assert!(starts.contains(start_key("be").unwrap()));
        assert!(starts.contains(start_key("alph").unwrap()));
    }

    #[test]
    fn segments_match_the_joined_path() {
        let f = FileInfo::new(
            vec!["Show.Name.S01".into(), "Show.Name.S01E01.WEB-DL.mkv".into()],
            1,
        );
        let keys = DocKeys::new("", std::slice::from_ref(&f));
        let keys: IdSet = keys.text.keys().copied().collect();
        assert_eq!(keys, tokenizer_keys(&f.path.join("/")));
    }

    #[test]
    fn gates() {
        let g =
            |q: &str| crate::matcher::gate(&compile(&parse(q).unwrap()), &mut Clauses::default());
        let k = |t: &str| term_hash(t);
        const GB: u64 = 1 << 30;
        assert_eq!(g("x264 size:>3GB"), Gate::Size(3 * GB + 1, u64::MAX));
        assert_eq!(g("file:(x264 size:<1GB)"), Gate::FileSize(0, GB - 1));
        assert_eq!(g("x264 type:software"), Gate::Tag(tag_key("type:software")));
        assert_eq!(g("\"mkv sample\""), Gate::Pair(k("mkv"), k("sample")));
        // A phrase's first two tokens: `1080p` is `1080` and `p`.
        assert_eq!(g("\"1080p mkv\""), Gate::Pair(k("1080"), k("p")));
        assert_eq!(
            g("mkv \"1080p x264\" size:>1GB"),
            Gate::Size(GB + 1, u64::MAX)
        );
        assert_eq!(g("webdz*"), Gate::Prefix(0));
        // Nothing every match needs, or nothing the gate can read.
        assert_eq!(g("x264 | size:>3GB"), Gate::None);
        assert_eq!(g("-(size:>3GB)"), Gate::None);
        assert_eq!(g("title:\"mkv 1080p\""), Gate::None);
        assert_eq!(g("x264 (type:software | type:movie)"), Gate::None);
        assert_eq!(g("x264"), Gate::None);
        // A negated word anywhere, and fuzzy words outside titles.
        assert_eq!(g("x264 -1080p"), Gate::Lacks(0));
        assert_eq!(g("x264 -path:1080p"), Gate::None);
        assert_eq!(g("~matrx"), Gate::Fuzzy(0));
        assert_eq!(g("title:~matrx"), Gate::None);
        assert_eq!(g("x264 size:>3GB -1080p"), Gate::Size(3 * GB + 1, u64::MAX));
    }

    /// Rules are turned away by their gates as the cheap check would.
    #[test]
    fn gated_rules_are_met_only_when_they_pass() {
        let rule = |id: u32, q: &str| UserRule {
            id,
            query: parse(q).unwrap(),
            action: crate::Action::Hide,
            enabled: true,
            shadow_until: None,
            unless: None,
        };
        let list = RuleList::from(vec![
            rule(1, "x264 size:>3GB"),
            rule(2, "\"1080p x264\""),
            rule(3, "\"x264 1080p\""),
            rule(4, "file:(x264 size:<1MB)"),
            rule(5, "size:<1GB"),
            rule(6, "sho*"),
            rule(7, "shx*"),
        ]);
        let ids = |size: u64| {
            let files = [FileInfo::new(vec!["Show.1080p.x264.mkv".into()], size)];
            let item = crate::core::Item {
                hashes: &[[0; 20]],
                name: "Show.1080p.x264",
                files: &files,
                content_type: lodestar_classify::ContentType::Video,
            };
            let doc = crate::matcher::Doc::new(&item, None);
            doc.candidates(&list, &[])
                .iter()
                .map(|&i| list[i as usize].id)
                .collect::<Vec<_>>()
        };
        // `"x264 1080p"` passes its gate (`x` then `264`), and the cheap
        // check turns it away.
        assert_eq!(ids(4 << 30), [1, 2, 3, 6]);
        assert_eq!(ids(1 << 19), [2, 3, 4, 5, 6]);
    }

    #[test]
    fn the_index_follows_changes() {
        static NO_TAGS: std::sync::LazyLock<IdSet> = std::sync::LazyLock::new(IdSet::default);
        let rule = |id: u32, q: &str| UserRule {
            id,
            query: parse(q).unwrap(),
            action: crate::Action::Hide,
            enabled: true,
            shadow_until: None,
            unless: None,
        };
        let mut list = RuleList::from(vec![
            rule(1, "alpha"),
            rule(2, "size:>1GB"),
            rule(3, "beta"),
        ]);
        let keys = DocKeys::new("Alpha.Gamma", &[]);
        let ids = |l: &RuleList| {
            l.candidates(&keys, &|| &NO_TAGS, |_, _| true)
                .iter()
                .map(|&i| l[i as usize].id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&list), [1, 2]);
        let shared = list.clone();
        list[2].query = parse("gamma").unwrap();
        assert_eq!(ids(&list), [1, 2, 3]);
        assert_eq!(ids(&shared), [1, 2], "a clone keeps its own index");
        list.push(rule(4, "alpha | delta"));
        assert_eq!(ids(&list), [1, 2, 3, 4]);
        // A rule switched off isn't looked at, until it's switched on.
        list[0].enabled = false;
        assert_eq!(ids(&list), [2, 3, 4]);
        list[0].enabled = true;
        assert_eq!(ids(&list), [1, 2, 3, 4]);
    }
}
