//! The name tokenizer (architecture §8, "the most important quality
//! lever"). Torrent names are dense with punctuation and run-together
//! words: `Show.Name.S01E02.1080p.WEB-DL.DD+5.1.x265-GROUP`.
//!
//! - Split on whitespace and punctuation, then inside each word at
//!   camelCase and letter/digit boundaries (`S01E02` → `s 01 e 02`).
//! - Also emit the compound, at the position of its first part, so both
//!   `s01e02` and the phrase `s 01 e 02` match: `x265`, `1080p`,
//!   `showname`. Short pairs joined by `.` or `-` become one compound too
//!   (`5.1` → `51`, `WEB-DL` → `webdl`, `H.264` → `h264`, `24-96` →
//!   `2496`), and a trailing `+` is kept (`DD+` → `dd+`).
//! - Fold: compatibility decomposition (full-width `１０８０ｐ` → `1080p`),
//!   diacritics removed, a few letters expanded (`ß` → `ss`), lowercase.
//! - Composed first (NFC; NFKC for half-width katakana), so decomposed
//!   kana and Hangul jamo give the chars an input method types.
//! - CJK runs become overlapping bigrams (a dictionary segmenter is an
//!   optional download later, §11).
//!
//! The same function tokenizes queries, so both sides always agree.
//! Input is untrusted: output is bounded, the work is bounded by a
//! [`Budget`], and offsets always land on char boundaries of the original
//! text.

use unicode_normalization::char::{canonical_combining_class, compose, is_combining_mark};
use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfc_quick};

/// Tokens longer than this (in bytes) are dropped.
pub const MAX_TOKEN_BYTES: usize = 64;
/// Words longer than this (in chars) aren't split into parts: they're
/// hashes or junk, and their parts would only bloat the index.
const MAX_SPLIT_CHARS: usize = 24;

/// Work units a char costs when it folds as it is (ASCII, CJK). A unit is
/// about the same time whatever the text (measured, X-sec-S2-01-10).
const FAST_CHAR: usize = 1;
/// Work units a char costs when it takes the composing or decomposing
/// path.
const SLOW_CHAR: usize = 8;
/// Work units each normalized char costs.
const NORMALIZED_CHAR: usize = 1;
/// Work units each decomposed char past one per char read costs on top,
/// whether it's kept or, as a combining mark, dropped.
const EXPANDED_CHAR: usize = 7;

/// What normalizing `read` chars costs on the `slow` path or not, when
/// they decompose into `decomposed` chars and `made` normalized chars are
/// kept.
const fn units(read: usize, decomposed: usize, made: usize, slow: bool) -> usize {
    let per = if slow { SLOW_CHAR } else { FAST_CHAR };
    read * per + made * NORMALIZED_CHAR + decomposed.saturating_sub(read) * EXPANDED_CHAR
}

/// The longest text any parser hands the tokenizer, in bytes: a decoded
/// torrent name (`lodestar_pipeline::wire::results::MAX_NAME`). Paths,
/// titles and queries are shorter.
pub const MAX_TEXT_BYTES: usize = 16 << 10;
/// The most work units one byte of text can cost, whatever the char:
/// `every_char_fits_the_text_budget` checks it against every char.
const MAX_UNITS_PER_BYTE: usize = 49;
/// The work one text may take ([`tokenize_into`], [`tokenize`],
/// [`NameTokenizer`]): enough for every text up to [`MAX_TEXT_BYTES`],
/// so their tokens never depend on it.
pub const MAX_TEXT_WORK: usize = MAX_TEXT_BYTES * MAX_UNITS_PER_BYTE;

/// How much tokenizing work may still be done, in units: each char read
/// and each normalized char costs some. Once it runs out, normalizing
/// stops at a char boundary, and the text is tokenized as far as it got:
/// its tokens are a prefix of the whole text's. Within the budget, the
/// tokens are exactly what an unlimited tokenizer makes.
///
/// One budget can be shared across many texts ([`tokenize_budgeted`]),
/// which bounds the work for all of them together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    left: usize,
}

impl Budget {
    pub const fn new(units: usize) -> Self {
        Self { left: units }
    }

    /// The units left.
    pub const fn left(&self) -> usize {
        self.left
    }

    pub const fn is_spent(&self) -> bool {
        self.left == 0
    }

    /// Takes `n` units if there are that many; otherwise empties the
    /// budget and returns `false`.
    pub fn take(&mut self, n: usize) -> bool {
        match self.left.checked_sub(n) {
            Some(left) => {
                self.left = left;
                true
            }
            None => {
                self.left = 0;
                false
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokKind {
    /// A word or a piece of one.
    Part,
    /// A whole word that also split into parts at case or digit
    /// boundaries (`x265`, `s01e02`, `showname`), at its first part's
    /// position. Indexing always emits it with its parts, so a query can
    /// match it instead of phrasing the parts (which may be very common:
    /// the `p` of `1080p`).
    Whole,
    /// Words joined across punctuation (`webdl`, `51`) or with a trailing
    /// `+` (`dd+`), at the first word's position.
    Compound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tok {
    pub text: String,
    /// Byte range in the original text.
    pub from: usize,
    pub to: usize,
    pub position: usize,
    pub kind: TokKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Upper,
    Lower,
    /// Letters without case (Arabic, Thai, …).
    Letter,
    Digit,
    Cjk,
    Plus,
    Sep,
}

/// One normalized char with the byte range of the original char it came
/// from.
#[derive(Debug, Clone, Copy)]
struct NChar {
    c: char,
    from: usize,
    to: usize,
    class: Class,
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF   // Hiragana, Katakana
        | 0x31F0..=0x31FF // Katakana extensions
        | 0x3400..=0x4DBF // CJK extension A
        | 0x4E00..=0x9FFF // CJK unified
        | 0xAC00..=0xD7AF // Hangul syllables
        | 0x1100..=0x11FF // Hangul jamo
        | 0x3130..=0x318F // Hangul compatibility jamo
        | 0xF900..=0xFAFF // CJK compatibility
        | 0x20000..=0x2A6DF)
}

fn classify(c: char) -> Class {
    if c == '+' {
        Class::Plus
    } else if is_cjk(c) {
        Class::Cjk
    } else if c.is_numeric() {
        Class::Digit
    } else if c.is_uppercase() {
        Class::Upper
    } else if c.is_lowercase() {
        Class::Lower
    } else if c.is_alphabetic() {
        Class::Letter
    } else {
        Class::Sep
    }
}

/// Letters NFKD doesn't decompose.
fn expand(c: char) -> Option<&'static str> {
    Some(match c {
        'ß' => "ss",
        'ẞ' => "SS",
        'æ' => "ae",
        'Æ' => "AE",
        'œ' => "oe",
        'Œ' => "OE",
        'ø' => "o",
        'Ø' => "O",
        'đ' | 'ð' => "d",
        'Đ' | 'Ð' => "D",
        'ł' => "l",
        'Ł' => "L",
        'þ' => "th",
        'Þ' => "TH",
        'ı' => "i",
        _ => return None,
    })
}

/// The longest prefix of `text`, cut at a char boundary, that is at most
/// `bytes` long.
fn prefix(text: &str, bytes: usize) -> &str {
    if text.len() <= bytes {
        return text;
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// `text`'s normalized chars, as far as `budget` reaches (a char, or a
/// composing run, is either normalized whole or not at all), and whether
/// that's the whole text.
fn normalize(text: &str, budget: &mut Budget) -> (Vec<NChar>, bool) {
    if budget.is_spent() {
        return (Vec::new(), text.is_empty());
    }
    // The path is the whole text's, whatever the budget: the composing
    // path gives a char its run's bytes, the per-char one only its own, so
    // a prefix that took another path than its text would give tokens
    // with other offsets (X-search-tokenizer-prefix). These checks read
    // past what the budget pays for, once: a text cut short leaves the
    // budget spent, and a spent budget reads nothing.
    let ascii = text.is_ascii();
    let composed = ascii
        || (is_nfc_quick(text.chars()) == IsNormalized::Yes
            && !text.chars().any(is_half_width_kana));
    // Every char costs at least one unit and is at most four bytes, so
    // nothing past this prefix can be reached.
    let whole = text.len();
    let text = prefix(text, budget.left().saturating_mul(4));
    let cut = text.len() < whole;
    let mut out = Vec::with_capacity(text.len());
    // Composed text (nearly every name) skips the composing pass: ASCII at
    // once, the rest after a quick NFC check.
    let ascii_work = text.len().saturating_mul(units(1, 1, 1, false));
    if ascii && budget.left() >= ascii_work {
        // Each ASCII char folds to itself: the same work as char by char.
        budget.take(ascii_work);
        for (from, ch) in text.char_indices() {
            fold(ch, from, from + 1, &mut out);
        }
        return (out, !cut);
    }
    if composed {
        for (from, ch) in text.char_indices() {
            let before = out.len();
            let (decomposed, slow) = fold(ch, from, from + ch.len_utf8(), &mut out);
            if !budget.take(units(1, decomposed, out.len() - before, slow)) {
                out.truncate(before);
                return (out, false);
            }
        }
        return (out, !cut);
    }
    // Composed before classifying (SEARCH-04): a name stored decomposed
    // (macOS file names often are) must give the same chars as the
    // composed text an input method types. Each run of a starter and what
    // composes with it is composed as one, and every char it gives keeps
    // the run's byte range.
    let mut run = String::new();
    let mut start = 0;
    let mut last = None;
    for (from, ch) in text.char_indices() {
        if !last.is_some_and(|prev| attaches(prev, ch)) && !run.is_empty() {
            if !compose_run_within(&run, start, from, &mut out, budget) {
                return (out, false);
            }
            run.clear();
        }
        if run.is_empty() {
            start = from;
        }
        run.push(ch);
        last = Some(ch);
    }
    let done = run.is_empty() || compose_run_within(&run, start, text.len(), &mut out, budget);
    (out, done && !cut)
}

/// [`compose_run`] if `budget` pays for it, returning whether it did.
fn compose_run_within(
    run: &str,
    from: usize,
    to: usize,
    out: &mut Vec<NChar>,
    budget: &mut Budget,
) -> bool {
    let read = run.chars().count();
    if !budget.take(units(read, 0, 0, true)) {
        return false;
    }
    let before = out.len();
    let decomposed = compose_run(run, from, to, out);
    let made = out.len() - before;
    if !budget.take(units(read, decomposed, made, true) - units(read, 0, 0, true)) {
        out.truncate(before);
        return false;
    }
    true
}

/// Half-width katakana and its voiced marks: compatibility forms that
/// NFC leaves alone.
fn is_half_width_kana(c: char) -> bool {
    matches!(c as u32, 0xFF61..=0xFF9F)
}

/// Whether `ch` belongs to the run that `prev` ends: a combining mark, a
/// Hangul vowel or final jamo, a half-width voiced mark, or a char that
/// composes with `prev`.
///
/// - A stray vowel jamo or voiced mark after an unrelated char (`aᆫ`)
///   joins its run too, so every char the run gives takes the whole
///   run's bytes: a highlight there also covers the stray mark. Offsets
///   still land on char boundaries.
/// - `prev` is the last raw char, not what the run composes to so far, so
///   a chain of starters that compose in turn (Kannada U+0CC6 U+0CC2
///   U+0CD5) splits into two runs and can differ from whole-string NFC.
///   That's only outside CJK, where [`fold`]'s NFKD and mark removal give
///   the same chars either way, so names and queries still agree.
fn attaches(prev: char, ch: char) -> bool {
    canonical_combining_class(ch) != 0
        || matches!(ch as u32, 0x1160..=0x11FF | 0xFF9E | 0xFF9F)
        || compose(prev, ch).is_some()
}

/// Composes `run` (bytes `from..to` of the text) and folds what it gives.
/// Half-width katakana takes the compatibility composition, so `ｶﾞ` is
/// `ガ` rather than `カ` with its mark dropped.
/// Returns how many chars [`fold`] decomposed them into.
fn compose_run(run: &str, from: usize, to: usize, out: &mut Vec<NChar>) -> usize {
    if run.chars().any(is_half_width_kana) {
        run.nfkc().map(|c| fold(c, from, to, out).0).sum()
    } else {
        run.nfc().map(|c| fold(c, from, to, out).0).sum()
    }
}

/// Folds one char that came from bytes `from..to` of the text, and
/// returns how many chars it decomposed into, the combining marks it
/// dropped included, and whether it took the decomposing path.
fn fold(ch: char, from: usize, to: usize, out: &mut Vec<NChar>) -> (usize, bool) {
    let mut push = |c: char| {
        out.push(NChar {
            c,
            from,
            to,
            class: classify(c),
        })
    };
    if let Some(s) = expand(ch) {
        s.chars().for_each(&mut push);
        return (s.chars().count(), true);
    }
    // NFKD would split Hangul syllables into jamo; CJK needs no folding.
    if ch.is_ascii() || is_cjk(ch) {
        push(ch);
        return (1, false);
    }
    let mut decomposed = 0;
    for c in std::iter::once(ch).nfkd() {
        decomposed += 1;
        if !is_combining_mark(c) {
            match expand(c) {
                Some(s) => s.chars().for_each(&mut push),
                None => push(c),
            }
        }
    }
    (decomposed, true)
}

/// A run of letters and digits, or of CJK chars.
struct Atom {
    start: usize,
    end: usize,
    cjk: bool,
}

/// Splits a word into parts at camelCase and letter/digit boundaries.
fn parts(chars: &[NChar]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    for i in 1..chars.len() {
        // Chars expanded from one original char (Æ → AE) stay together.
        if chars[i].from == chars[i - 1].from {
            continue;
        }
        let (a, b) = (chars[i - 1].class, chars[i].class);
        let digit_edge = (a == Class::Digit) != (b == Class::Digit);
        let lower_upper = a == Class::Lower && b == Class::Upper;
        // "XMLParser": break before the last capital of a capital run.
        let acronym_end = a == Class::Upper
            && b == Class::Upper
            && chars.get(i + 1).is_some_and(|n| n.class == Class::Lower);
        if digit_edge || lower_upper || acronym_end {
            out.push((start, i));
            start = i;
        }
    }
    out.push((start, chars.len()));
    out
}

fn lower(chars: &[NChar]) -> String {
    chars.iter().flat_map(|n| n.c.to_lowercase()).collect()
}

fn all(chars: &[NChar], class: Class) -> bool {
    chars.iter().all(|n| n.class == class)
}

fn is_letters(chars: &[NChar]) -> bool {
    chars
        .iter()
        .all(|n| matches!(n.class, Class::Upper | Class::Lower | Class::Letter))
}

/// Whether two words joined by `sep` are one token in practice.
fn joins(a: &[NChar], sep: char, b: &[NChar]) -> bool {
    let digits = |w: &[NChar]| all(w, Class::Digit) && w.len() <= 3;
    match sep {
        // 5.1, 7.1, 2.0; H.264.
        '.' => (digits(a) && digits(b)) || (is_letters(a) && a.len() <= 2 && digits(b)),
        // 24-96; WEB-DL, Blu-ray, DTS-HD; AC-3.
        '-' => {
            (digits(a) && digits(b))
                || (is_letters(a) && a.len() <= 4 && (is_letters(b) || digits(b)) && b.len() <= 4)
        }
        _ => false,
    }
}

/// Appends the tokens of `text` to `out`, numbering positions from
/// `position`, and returns the next free position. Stops after `max`
/// tokens in total in `out`, or when the text's [`MAX_TEXT_WORK`] runs
/// out.
pub fn tokenize_into(text: &str, position: usize, out: &mut Vec<Tok>, max: usize) -> usize {
    tokenize_budgeted(text, position, out, max, &mut Budget::new(MAX_TEXT_WORK))
}

/// At least the work normalizing `text` takes when it's tokenized, or
/// `at_most` if that's less (it stops counting there), and never more
/// than [`MAX_TEXT_WORK`], which bounds it anyway. Cheap to work out, for
/// a budget shared by texts that are tokenized elsewhere (the file
/// index's fields, in Tantivy's writer).
pub fn normalizing_work(text: &str, at_most: usize) -> usize {
    let at_most = at_most.min(MAX_TEXT_WORK);
    if text.is_ascii() {
        return text
            .len()
            .saturating_mul(units(1, 1, 1, false))
            .min(at_most);
    }
    // As in `normalize`: only composed text folds ASCII and CJK as it is.
    let composed =
        is_nfc_quick(text.chars()) == IsNormalized::Yes && !text.chars().any(is_half_width_kana);
    let mut work = 0;
    for c in text.chars() {
        work += if composed && (c.is_ascii() || is_cjk(c)) {
            units(1, 1, 1, false)
        } else {
            let mut n = 0;
            unicode_normalization::char::decompose_compatible(c, |_| n += 1);
            let n = n.max(expand(c).map_or(0, |s| s.chars().count()));
            // A decomposed char can expand again, to at most two.
            units(1, n, 2 * n, true)
        };
        if work >= at_most {
            return at_most;
        }
    }
    work
}

/// [`tokenize_into`] that also spends `budget`, so one budget bounds the
/// work for many texts. The text's own [`MAX_TEXT_WORK`] still applies.
pub fn tokenize_budgeted(
    text: &str,
    position: usize,
    out: &mut Vec<Tok>,
    max: usize,
    budget: &mut Budget,
) -> usize {
    let mut own = Budget::new(budget.left().min(MAX_TEXT_WORK));
    let start = own.left();
    let next = tokenize_within(text, position, out, max, &mut own);
    budget.left -= start - own.left();
    next
}

fn tokenize_within(
    text: &str,
    position: usize,
    out: &mut Vec<Tok>,
    max: usize,
    budget: &mut Budget,
) -> usize {
    let (mut chars, whole) = normalize(text, budget);
    if !whole {
        // Cut short: its last word may be cut too, and would give other
        // tokens than the whole word. What's left ends at a separator.
        let end = chars
            .iter()
            .rposition(|n| n.class == Class::Sep)
            .map_or(0, |i| i + 1);
        chars.truncate(end);
    }
    let mut atoms = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let class = chars[i].class;
        if matches!(class, Class::Sep | Class::Plus) {
            i += 1;
            continue;
        }
        let cjk = class == Class::Cjk;
        let start = i;
        while i < chars.len()
            && (chars[i].class == Class::Cjk) == cjk
            && !matches!(chars[i].class, Class::Sep | Class::Plus)
        {
            i += 1;
        }
        atoms.push(Atom { start, end: i, cjk });
    }

    let mut pos = position;
    let emit = |out: &mut Vec<Tok>, text: String, from: usize, to: usize, position: usize, kind| {
        if out.len() < max && !text.is_empty() && text.len() <= MAX_TOKEN_BYTES {
            out.push(Tok {
                text,
                from,
                to,
                position,
                kind,
            });
        }
    };
    for (k, atom) in atoms.iter().enumerate() {
        if out.len() >= max {
            break;
        }
        let word = &chars[atom.start..atom.end];
        let (from, to) = (word[0].from, word[word.len() - 1].to);
        if atom.cjk {
            if word.len() == 1 {
                emit(out, lower(word), from, to, pos, TokKind::Part);
                pos += 1;
            } else {
                for (j, pair) in word.windows(2).enumerate() {
                    emit(
                        out,
                        lower(pair),
                        pair[0].from,
                        pair[1].to,
                        pos + j,
                        TokKind::Part,
                    );
                }
                pos += word.len() - 1;
            }
            continue;
        }
        let first = pos;
        let split = if word.len() > MAX_SPLIT_CHARS {
            vec![(0, word.len())]
        } else {
            parts(word)
        };
        if split.len() > 1 {
            emit(out, lower(word), from, to, first, TokKind::Whole);
        }
        for (s, e) in &split {
            let p = &word[*s..*e];
            emit(
                out,
                lower(p),
                p[0].from,
                p[p.len() - 1].to,
                pos,
                TokKind::Part,
            );
            pos += 1;
        }
        // A trailing plus: DD+, C++.
        let pluses = chars[atom.end..]
            .iter()
            .take_while(|n| n.class == Class::Plus)
            .count();
        if (1..=2).contains(&pluses) {
            let end = chars[atom.end + pluses - 1].to;
            emit(
                out,
                lower(word) + &"+".repeat(pluses),
                from,
                end,
                first,
                TokKind::Compound,
            );
        }
        // Joined to the next word by a single '.' or '-'.
        if let Some(next) = atoms.get(k + 1)
            && !next.cjk
            && next.start == atom.end + 1
        {
            let sep = chars[atom.end].c;
            let other = &chars[next.start..next.end];
            if joins(word, sep, other) {
                let text = lower(word) + &lower(other);
                emit(
                    out,
                    text,
                    from,
                    other[other.len() - 1].to,
                    first,
                    TokKind::Compound,
                );
            }
        }
    }
    pos
}

/// The tokens of `text`, positions from 0.
pub fn tokenize(text: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    tokenize_into(text, 0, &mut out, usize::MAX);
    out
}

/// The same chain as a Tantivy tokenizer, registered for the text fields.
#[derive(Debug, Clone, Default)]
pub struct NameTokenizer {
    buf: Vec<tantivy::tokenizer::Token>,
}

pub const NAME_TOKENIZER: &str = "lodestar_name";

/// Tokens per value, so a hostile 64 KiB name can't explode the index.
pub const MAX_NAME_TOKENS: usize = 512;

#[derive(Debug)]
pub struct NameTokenStream<'a> {
    tokens: &'a [tantivy::tokenizer::Token],
    index: Option<usize>,
}

impl tantivy::tokenizer::Tokenizer for NameTokenizer {
    type TokenStream<'a> = NameTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> NameTokenStream<'a> {
        self.buf.clear();
        let mut toks = Vec::new();
        tokenize_into(text, 0, &mut toks, MAX_NAME_TOKENS);
        self.buf.extend(toks.into_iter().map(to_tantivy));
        NameTokenStream {
            tokens: &self.buf,
            index: None,
        }
    }
}

impl tantivy::tokenizer::TokenStream for NameTokenStream<'_> {
    fn advance(&mut self) -> bool {
        let next = self.index.map_or(0, |i| i + 1);
        self.index = Some(next);
        next < self.tokens.len()
    }

    fn token(&self) -> &tantivy::tokenizer::Token {
        &self.tokens[self.index.expect("advance first")]
    }

    fn token_mut(&mut self) -> &mut tantivy::tokenizer::Token {
        unreachable!("token filters aren't used with this tokenizer")
    }
}

pub(crate) fn to_tantivy(t: Tok) -> tantivy::tokenizer::Token {
    tantivy::tokenizer::Token {
        offset_from: t.from,
        offset_to: t.to,
        position: t.position,
        text: t.text,
        position_length: 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(s: &str) -> Vec<String> {
        tokenize(s).into_iter().map(|t| t.text).collect()
    }

    fn at(s: &str) -> Vec<(String, usize)> {
        tokenize(s)
            .into_iter()
            .map(|t| (t.text, t.position))
            .collect()
    }

    #[test]
    fn release_names() {
        let t = texts("Show.Name.S01E02.1080p.WEB-DL.DD+5.1.x265-GROUP");
        for want in [
            "show", "name", "s01e02", "s", "01", "e", "02", "1080p", "1080", "p", "web", "dl",
            "webdl", "dd", "dd+", "5", "1", "51", "x265", "x", "265", "group",
        ] {
            assert!(t.contains(&want.to_string()), "{want} missing from {t:?}");
        }
        // "265-GROUP" isn't a compound (GROUP is too long).
        assert!(!t.contains(&"265group".to_string()));
    }

    #[test]
    fn compounds_share_the_first_part_position() {
        assert_eq!(
            at("S01E02 x265"),
            vec![
                ("s01e02".into(), 0),
                ("s".into(), 0),
                ("01".into(), 1),
                ("e".into(), 2),
                ("02".into(), 3),
                ("x265".into(), 4),
                ("x".into(), 4),
                ("265".into(), 5),
            ]
        );
        assert_eq!(
            at("WEB-DL H.264"),
            vec![
                ("web".into(), 0),
                ("webdl".into(), 0),
                ("dl".into(), 1),
                ("h".into(), 2),
                ("h264".into(), 2),
                ("264".into(), 3),
            ]
        );
    }

    #[test]
    fn camel_case_and_acronyms() {
        assert_eq!(texts("ShowName"), ["showname", "show", "name"]);
        assert_eq!(texts("XMLParser"), ["xmlparser", "xml", "parser"]);
        assert_eq!(texts("iPhone"), ["iphone", "i", "phone"]);
        assert_eq!(
            texts("C++ 24-96 2019-2020"),
            ["c", "c++", "24", "2496", "96", "2019", "2020"]
        );
    }

    #[test]
    fn folding() {
        assert_eq!(texts("Amélie"), ["amelie"]);
        assert_eq!(texts("Straße"), ["strasse"]);
        assert_eq!(texts("Ærø Łódź"), ["aero", "lodz"]);
        assert_eq!(texts("１０８０ｐ"), ["1080p", "1080", "p"]);
        assert_eq!(texts("ΣΟΦΙΑ"), ["σοφια"]);
    }

    #[test]
    fn cjk_bigrams() {
        assert_eq!(at("千と千尋の神隠し"), {
            let s: Vec<char> = "千と千尋の神隠し".chars().collect();
            s.windows(2)
                .enumerate()
                .map(|(i, w)| (w.iter().collect::<String>(), i))
                .collect::<Vec<_>>()
        });
        assert_eq!(texts("第01集"), ["第", "01", "集"]);
        assert_eq!(texts("한국어 Drama"), ["한국", "국어", "drama"]);
    }

    /// SEARCH-04: decomposed kana and Hangul jamo, and half-width kana,
    /// give the tokens of the composed text an input method types.
    #[test]
    fn decomposed_and_half_width_forms_match_the_composed_text() {
        let nfd: String = "ガンダム".nfd().collect();
        assert_ne!(nfd, "ガンダム");
        assert_eq!(texts(&nfd), texts("ガンダム"));
        assert_eq!(texts("ｶﾞﾝﾀﾞﾑ"), texts("ガンダム"));
        let jamo: String = "한국어".nfd().collect();
        assert_ne!(jamo, "한국어");
        assert_eq!(texts(&jamo), ["한국", "국어"]);
        // Latin with a combining mark folds as the precomposed letter does.
        assert_eq!(texts("Ame\u{301}lie"), texts("Amélie"));
    }

    /// A token from a decomposed run spans every byte of it, so a
    /// highlight covers the whole of each char it shows.
    #[test]
    fn offsets_of_a_decomposed_name_cover_its_source_bytes() {
        let nfd: String = "ガンダム".nfd().collect();
        let toks = tokenize(&nfd);
        let spans: Vec<(&str, &str)> = toks
            .iter()
            .map(|t| (t.text.as_str(), &nfd[t.from..t.to]))
            .collect();
        let ga: String = "ガ".nfd().collect();
        let da: String = "ダ".nfd().collect();
        assert_eq!(
            spans,
            [
                ("ガン", format!("{ga}ン").as_str()),
                ("ンダ", format!("ン{da}").as_str()),
                ("ダム", format!("{da}ム").as_str()),
            ]
        );
    }

    #[test]
    fn hashes_stay_whole_and_limits_hold() {
        let hex = "a8f3c9e1b2d4f6a8c0e2b4d6f8a0c2e4b6d8f0a2";
        assert_eq!(texts(hex), [hex]);
        assert!(texts(&"x".repeat(100)).is_empty(), "over the length cap");
        let mut out = Vec::new();
        tokenize_into(&"a ".repeat(1000), 0, &mut out, 10);
        assert_eq!(out.len(), 10);
    }

    #[test]
    fn offsets_point_into_the_original() {
        let s = "Amélie.2001.１０８０ｐ";
        for t in tokenize(s) {
            assert!(
                s.is_char_boundary(t.from) && s.is_char_boundary(t.to),
                "{t:?}"
            );
        }
        let toks = tokenize(s);
        assert_eq!(&s[toks[0].from..toks[0].to], "Amélie");
    }

    /// The units tokenizing `text` takes, and its tokens, with `budget`.
    fn spend(text: &str, budget: usize) -> (usize, Vec<Tok>) {
        let mut b = Budget::new(budget);
        let mut out = Vec::new();
        tokenize_within(text, 0, &mut out, MAX_NAME_TOKENS, &mut b);
        (budget - b.left(), out)
    }

    /// Each char's normalizing work, whichever path it takes, is within
    /// [`MAX_UNITS_PER_BYTE`] of its bytes, so every text up to
    /// [`MAX_TEXT_BYTES`] fits [`MAX_TEXT_WORK`] and its tokens never
    /// depend on it: a text of that length made of the char that costs
    /// the most still keeps its last word.
    #[test]
    fn every_char_fits_the_text_budget() {
        let mut most = 0.0f64;
        let mut at = 'a';
        for c in (0..=0x10FFFF).filter_map(char::from_u32) {
            let mut b = Budget::new(usize::MAX);
            let mut buf = [0; 4];
            let text = c.encode_utf8(&mut buf);
            let _ = normalize(text, &mut b);
            let spent = usize::MAX - b.left();
            assert!(spent <= normalizing_work(text, usize::MAX), "{c:?}");
            let per = spent as f64 / c.len_utf8() as f64;
            assert!(per <= MAX_UNITS_PER_BYTE as f64, "{c:?}: {per}");
            if per > most {
                (most, at) = (per, c);
            }
        }
        assert!(
            most > (MAX_UNITS_PER_BYTE - 1) as f64,
            "no tighter bound: {most}"
        );
        assert_eq!(MAX_TEXT_WORK, MAX_TEXT_BYTES * MAX_UNITS_PER_BYTE);
        for fill in [at.to_string(), format!("{at} ")] {
            let word = " lastword";
            let mut text = fill.repeat((MAX_TEXT_BYTES - word.len()) / fill.len());
            text.push_str(word);
            assert!(text.len() <= MAX_TEXT_BYTES);
            let toks = tokenize(&text);
            assert_eq!(toks.last().map(|t| t.text.as_str()), Some("lastword"));
        }
    }

    /// A text tokenized within a budget gives a prefix of its tokens, and
    /// all of them once the budget covers its whole work.
    #[test]
    fn budgeted_tokens_match_unbudgeted_within_budget() {
        for text in [
            "Show.Name.S01E02.1080p.WEB-DL.DD+5.1.x265-GROUP",
            "千と千尋の神隠し 한국어 Drama",
            "ｶﾞﾝﾀﾞﾑ e\u{301}te\u{301} Straße Ærø",
            "ﬁle №5 ① ㍻ Ⅻ ¼ x\u{301}\u{301}",
            // X-search-tokenizer-prefix: a prefix that passes the NFC
            // quick check (a mark that composes with nothing) of a text
            // that doesn't (a decomposed é at the end) takes the text's
            // composing path, so the mark's run keeps its bytes.
            // Long enough that a budget paying for the first word cuts
            // the text by bytes first.
            "Ox\u{335} then a tail of plain words long enough to pass the cut e\u{301}",
        ] {
            let (whole, all) = spend(text, MAX_TEXT_WORK);
            assert!(whole < MAX_TEXT_WORK);
            assert_eq!(spend(text, whole), (whole, all.clone()), "{text}");
            for budget in 0..whole {
                let (spent, some) = spend(text, budget);
                assert!(spent <= budget, "{text} at {budget}");
                assert!(all.starts_with(&some), "{text} at {budget}: {some:?}");
                for t in &some {
                    assert!(text.is_char_boundary(t.from) && text.is_char_boundary(t.to));
                }
            }
        }
    }

    proptest::proptest! {
        #[test]
        fn any_text_within_budget_is_tokenized_whole(
            text in "\\PC{0,60}",
            cut in 0usize..400,
        ) {
            let (whole, all) = spend(&text, MAX_TEXT_WORK);
            proptest::prop_assert!(whole <= text.len() * MAX_UNITS_PER_BYTE);
            proptest::prop_assert!(whole <= normalizing_work(&text, usize::MAX));
            let (spent, some) = spend(&text, cut);
            proptest::prop_assert!(spent <= cut);
            proptest::prop_assert!(all.starts_with(&some));
            if cut >= whole {
                proptest::prop_assert_eq!(some, all);
            }
        }
    }

    /// One budget spends across texts: what the first takes, the second
    /// doesn't get.
    #[test]
    fn budget_spends_across_texts() {
        let (first, _) = spend("alpha beta", MAX_TEXT_WORK);
        let mut b = Budget::new(first);
        let mut out = Vec::new();
        tokenize_budgeted("alpha beta", 0, &mut out, 100, &mut b);
        assert!(b.is_spent());
        tokenize_budgeted("gamma", 2, &mut out, 100, &mut b);
        let texts: Vec<_> = out.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(texts, ["alpha", "beta"]);
    }

    /// One text's work is bounded whatever its length and chars: what it
    /// reads and makes stays within [`MAX_TEXT_WORK`], however much more
    /// the text holds.
    #[test]
    fn text_work_is_bounded() {
        let every: String = (0..=0x10FFFF).filter_map(char::from_u32).collect();
        let blank = "-.".repeat(MAX_TEXT_WORK);
        for text in [every.clone(), every.repeat(2), blank] {
            let mut b = Budget::new(MAX_TEXT_WORK);
            let (made, whole) = normalize(&text, &mut b);
            assert!(!whole);
            // Each normalized char and each char read costs at least one
            // unit, and a char is at most four bytes.
            assert!(made.len() <= MAX_TEXT_WORK);
            let read = made.last().map_or(0, |n| n.to);
            assert!(read <= 4 * MAX_TEXT_WORK);
            assert!(read < text.len(), "stops short of the end");
            let mut out = Vec::new();
            tokenize_into(&text, 0, &mut out, usize::MAX);
            assert!(out.iter().all(|t| t.to <= read));
        }
    }
}
