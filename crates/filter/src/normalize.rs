//! Normalization for matching (§20.4): text in, hashed tokens out.
//!
//! - Compatibility decomposition, diacritics removed, lowercase
//!   (full-width `ｐ` → `p`, `é` → `e`).
//! - Look-alike letters mapped to Latin (Cyrillic `р` → `p`, Greek `ο` →
//!   `o`): the common confusables, not the whole UTS #39 table.
//! - A word's other readings beside it as extra tokens ([`Kind`]),
//!   evidence for the core only: its look-alikes by the whole table
//!   ([`alike`]), and its digits as letters ([`extra_forms`]).
//! - Characters that render as nothing (zero-width and other invisible
//!   format characters, tag characters, blank fillers) removed, so they
//!   can't split a word. The format characters that show, and the line and
//!   paragraph separators, are removed too; the earlier reading
//!   ([`Tokenizer::splitting`]) keeps them as word breaks.
//! - Words split at letter/digit boundaries (`16yo` → `16 yo`), with the
//!   whole word kept at the first part's position.
//! - Letter-for-number swaps undone as an alternative form (`h3ll0` also
//!   reads as `hello`; `@` and `$` count as `a` and `s` inside words).
//! - Spelled-out words joined (`h.e.l.l.o` also reads as `hello`), and as
//!   an extra token with each letter read in its other ways.
//!
//! Alternatives share their word's position, so windows (`within 8
//! tokens`) measure words, however they're written. Input is untrusted:
//! the token count is capped and the read metered. Every word is split
//! and re-read, however long, but an info hash in hex, which is kept
//! whole.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::hash::term_hash;
use crate::memory;

mod confusables;

/// Tokens kept per text (a name or one file path), and per torrent when
/// the core reads one whole ([`read_whole`]): a bound on memory. A
/// metered read that reaches it is past the core's budget, so the core
/// holds the torrent (CS-0a).
pub const MAX_TOKENS: usize = 1 << 19;
/// Single letters in a row that read as a spelled-out word.
const MIN_SPELLED: usize = 3;
/// How long a word that marks an age is where a row is read in more ways.
const MIN_TRIMMED_AGE: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    /// Word position in its text.
    pub pos: u32,
    pub hash: u64,
    pub kind: Kind,
}

/// What a token is. An extra one is another way to read its word (UTS #39
/// look-alikes, more letter-for-number swaps): evidence for a core rule
/// that holds, and nothing else. No context word, keyword entry,
/// exception, pack or rule of yours reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Word,
    /// All digits, at most three: its value.
    Number(u16),
    Extra,
    ExtraNumber(u16),
    /// Where a word that marks a number as an age ends, that many positions
    /// after it starts: next to what follows it. It's no word there. Less
    /// than zero where the first reading has fewer positions for it.
    ExtraEnd(i16),
}

/// Stored for an extra number, on top of its value: past any number's.
const EXTRA_STORED: u16 = 1 << 15;
/// Stored for a word's end, on top of its positions and [`FURTHEST`]: past
/// any number's.
const END_STORED: u16 = 1 << 14;
/// The most positions from a word's start to its end, either way.
const FURTHEST: i16 = (1 << 13) - 1;

impl Kind {
    /// [`Token::stored`] read back.
    pub(crate) fn from_stored(n: u16) -> Kind {
        match n {
            u16::MAX => Kind::Word,
            n if n == u16::MAX - 1 => Kind::Extra,
            n if n >= EXTRA_STORED => Kind::ExtraNumber(n - EXTRA_STORED),
            n if n >= END_STORED => Kind::ExtraEnd((n - END_STORED) as i16 - FURTHEST),
            n => Kind::Number(n),
        }
    }
}

impl Token {
    fn new(pos: u32, text: &str) -> Token {
        // At most three digits: the value fits, so it's folded directly.
        let kind =
            if !text.is_empty() && text.len() <= 3 && text.bytes().all(|b| b.is_ascii_digit()) {
                Kind::Number(text.bytes().fold(0u16, |n, b| n * 10 + u16::from(b - b'0')))
            } else {
                Kind::Word
            };
        Token {
            pos,
            hash: term_hash(text),
            kind,
        }
    }

    /// The value of an all-digit token of at most three digits.
    pub fn num(&self) -> Option<u16> {
        match self.kind {
            Kind::Number(n) | Kind::ExtraNumber(n) => Some(n),
            Kind::Word | Kind::Extra | Kind::ExtraEnd(_) => None,
        }
    }

    /// Evidence only ([`Kind`]).
    pub fn extra(&self) -> bool {
        matches!(
            self.kind,
            Kind::Extra | Kind::ExtraNumber(_) | Kind::ExtraEnd(_)
        )
    }

    /// The value a stored fixture keeps ([`Kind::from_stored`]).
    pub(crate) fn stored(&self) -> u16 {
        match self.kind {
            Kind::Number(n) => n,
            Kind::Word => u16::MAX,
            Kind::Extra => u16::MAX - 1,
            Kind::ExtraNumber(n) => EXTRA_STORED + n,
            Kind::ExtraEnd(n) => END_STORED + (n + FURTHEST) as u16,
        }
    }

    fn as_extra(self) -> Token {
        let kind = match self.kind {
            Kind::Number(n) | Kind::ExtraNumber(n) => Kind::ExtraNumber(n),
            Kind::Word | Kind::Extra => Kind::Extra,
            end @ Kind::ExtraEnd(_) => end,
        };
        Token { kind, ..self }
    }

    /// The word `hash`, which marks a number as an age, from position
    /// `start` to `end`: its end, or where both are one the word itself.
    fn age_word(hash: u64, start: u32, end: u32) -> Token {
        let after = i64::from(end) - i64::from(start);
        let furthest = i64::from(FURTHEST);
        Token {
            pos: end,
            hash,
            kind: match after.clamp(-furthest, furthest) as i16 {
                0 => Kind::Extra,
                n => Kind::ExtraEnd(n),
            },
        }
    }
}

/// A look-alike letter's Latin form.
fn confusable(c: char) -> char {
    match c {
        // Cyrillic.
        'а' => 'a',
        'в' => 'b',
        'е' | 'ё' => 'e',
        'к' => 'k',
        'м' => 'm',
        'н' => 'h',
        'о' => 'o',
        'р' => 'p',
        'с' => 'c',
        'т' => 't',
        'у' => 'y',
        'х' => 'x',
        'і' => 'i',
        'ј' => 'j',
        'ѕ' => 's',
        'ԁ' => 'd',
        'ԛ' => 'q',
        'ԝ' => 'w',
        // Greek.
        'α' => 'a',
        'β' => 'b',
        'ε' => 'e',
        'η' => 'n',
        'ι' => 'i',
        'κ' => 'k',
        'ν' => 'v',
        'ο' => 'o',
        'ρ' => 'p',
        'τ' => 't',
        'υ' => 'u',
        'χ' => 'x',
        // Latin look-alikes.
        'ı' => 'i',
        'ł' => 'l',
        'ø' => 'o',
        'đ' => 'd',
        'ħ' => 'h',
        'ŀ' => 'l',
        _ => c,
    }
}

/// Invisible characters that would otherwise split or disguise a word:
/// those that render as nothing (Unicode's Default_Ignorable_Code_Point,
/// which browsers and HarfBuzz hide). That is every format character
/// (category Cf, [`lodestar_metainfo::format_char`]) except the
/// [`visible_mark`] ones; U+2065, U+FFF0–FFF8 and U+E0000–E0FFF (the
/// tags and plane 14's unassigned code points); and fillers that show as
/// nothing (Hangul fillers, Khmer inherent vowels, variation selectors,
/// the Mongolian free variation selectors U+180B–180D and U+180F, the
/// combining grapheme joiner). The variation selectors, the Mongolian ones
/// and the combining grapheme joiner are combining marks too, which
/// [`plan_char`] drops before it reads this, so listing them changes no
/// reading: it keeps this exactly the Unicode set
/// (`docs/decisions/2026-11-21-X-filter-dicp-doc.md`).
#[inline]
fn invisible(c: char) -> bool {
    // Nothing below the soft hyphen is invisible.
    if c < '\u{00AD}' {
        return false;
    }
    matches!(
        c,
        '\u{034F}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{2065}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFF8}'
            | '\u{E0000}'..='\u{E0FFF}'
    ) || (lodestar_metainfo::format_char(c) && !visible_mark(c))
}

/// What the joined reading drops: the [`invisible`] characters and the
/// [`visible_mark`]s.
#[inline]
fn ignored(c: char) -> bool {
    invisible(c) || visible_mark(c)
}

/// The characters the joined reading ignores that the matching before
/// read as word breaks: the [`newly_ignored`] ones and the
/// [`visible_mark`]s. A text holding one is read both ways
/// (`docs/decisions/2026-11-02-F-normalize-invisible.md`,
/// `docs/decisions/2026-11-02-F-visible-format-two-readings.md`), and the
/// stricter verdict stands, so no text matches less than it did.
#[inline]
fn mark(c: char) -> bool {
    newly_ignored(c) || visible_mark(c)
}

/// The [`invisible`] characters that the matching before
/// F-normalize-invisible read as word breaks. Variation selectors
/// (U+E0100–E01EF) and the Mongolian free variation selectors (U+180B–180D,
/// U+180F) are combining marks, dropped either way, so a text holding one
/// needs no second reading.
fn newly_ignored(c: char) -> bool {
    matches!(
        c,
        '\u{2065}'
            | '\u{FFF0}'..='\u{FFF8}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// Whether some text may read differently with [`mark`]s as word breaks:
/// only non-ASCII text that holds one.
pub(crate) fn splits<'t>(texts: impl IntoIterator<Item = &'t str>) -> bool {
    texts
        .into_iter()
        .any(|t| !t.is_ascii() && t.chars().any(mark))
}

/// Format characters that show, and the line and paragraph separators:
/// the prepended concatenation marks (Arabic number signs, Syriac
/// abbreviation, Kaithi number signs), the interlinear annotation marks,
/// the Egyptian hieroglyph controls, U+2028 and U+2029. None is
/// default-ignorable: they render as a glyph, a box or a line break.
///
/// Read only as word breaks, one inside a word splits it past a term
/// (U+0605 and U+08E2 sit above the following letters, so the split hardly
/// shows); read only as nothing, one would join two words a reader sees
/// apart, so a rule for the second would miss. So the joined reading
/// ignores them, the earlier reading keeps them as breaks, and the
/// stricter verdict stands
/// (`docs/decisions/2026-11-02-F-visible-format-two-readings.md`).
fn visible_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0600}'..='\u{0605}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

fn leet(c: char) -> Option<char> {
    Some(match c {
        '0' => 'o',
        '1' => 'i',
        '3' => 'e',
        '4' => 'a',
        '5' => 's',
        '7' => 't',
        '@' => 'a',
        '$' => 's',
        _ => return None,
    })
}

/// Writes `text` into `form`, each character that stands for a letter
/// ([`leet`]) as what `of` makes of it and that letter. What's between
/// them is copied whole.
fn swap(text: &str, form: &mut String, mut of: impl FnMut(char, char) -> char) {
    form.clear();
    let mut rest = 0;
    for (i, b) in text.bytes().enumerate() {
        if let Some(letter) = leet(char::from(b)) {
            form.push_str(&text[rest..i]);
            form.push(of(char::from(b), letter));
            rest = i + 1;
        }
    }
    form.push_str(&text[rest..]);
}

/// ASCII bytes that start a word ([`START`]: letters and digits) or only
/// continue one (`@` and `$`).
const WORD: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut c = 0;
    while c < 256 {
        let b = c as u8;
        t[c] = if b.is_ascii_alphanumeric() {
            START
        } else if b == b'@' || b == b'$' {
            1
        } else {
            0
        };
        c += 1;
    }
    t
};
const START: u8 = 2;

/// Plans cached per tokenizer.
const PLANS: usize = 512;
/// Words longer than this aren't planned ahead.
const MAX_PLANNED_BYTES: usize = 64;

/// One word's tokens, positions relative to its first, and whether each
/// waits for room (the cap) when it's emitted.
#[derive(Debug, Default)]
struct Plan {
    /// The word as it was written: the cache key.
    key: String,
    /// The word in lowercase.
    word: String,
    /// Nothing but `@` and `$`: no tokens, and spelled-out runs go on.
    empty: bool,
    tokens: Vec<(Token, bool)>,
    /// Bytes its extra forms were made of ([`cost::FORMED_BYTE`]).
    formed: u32,
    advance: u32,
    /// A single letter, which may be part of a spelled-out word.
    letter: Option<char>,
    /// The metered read that last used it ([`Tokenizer::round`]).
    round: u32,
}

/// Character readings displaced from the cache during one metered read
/// ([`Tokenizer::char_spill`]): when a character finds its slot held by
/// another this read has used, the two trade places, so the slot holds
/// the latest and nothing this read has used is lost. The map's hash is
/// keyed at random (std's), so no choice of characters makes its
/// look-ups slow, and each look-up is charged the same
/// ([`cost::PROBED`]). Buffers are kept from read to read. Words have
/// their own store, [`WordSpill`].
///
/// Bounded by charges already paid: every entry was charged as new in
/// this read, at least [`cost::CHAR_PLAN`], so a read within the budget
/// keeps at most about `BUDGET / CHAR_PLAN` characters (checked in debug
/// builds). [`Tokenizer::meter`] empties it at the start of every read,
/// and the meter's guard (`Unmeter`) at its end, a panic included, so
/// nothing carries over between torrents.
#[derive(Debug)]
struct Spill<K, P> {
    map: std::collections::HashMap<K, P>,
    spare: Vec<P>,
    /// The most plans it held since it was last emptied, each asked for
    /// ([`Spill::room`]).
    most: usize,
}

impl<K, P> Default for Spill<K, P> {
    fn default() -> Self {
        Spill {
            map: std::collections::HashMap::new(),
            spare: Vec::new(),
            most: 0,
        }
    }
}

/// The most plans [`Spill`] keeps between reads; a larger read's are
/// freed when the next starts.
const SPILL_KEPT: usize = 1_024;

impl<K: std::hash::Hash + Eq, P> Spill<K, P> {
    /// What a plan of a character takes at most: its place in the table,
    /// twice over while it grows, and its two lists of steps.
    const PLAN: usize = 8 * size_of::<(K, P)>() + 1_024;

    /// Asks for one more plan ([`memory::take`]).
    fn room(&mut self) -> bool {
        if self.map.len() < self.most {
            return true;
        }
        let granted = memory::take(Self::PLAN);
        self.most += usize::from(granted);
        granted
    }

    /// Empties it for a new read, keeping some buffers.
    fn clear(&mut self) {
        memory::give(std::mem::take(&mut self.most) * Self::PLAN);
        if self.map.is_empty() {
            return;
        }
        for (_, plan) in self.map.drain() {
            if self.spare.len() < SPILL_KEPT {
                self.spare.push(plan);
            }
        }
        if self.map.capacity() > 2 * SPILL_KEPT {
            self.map = std::collections::HashMap::new();
        }
    }
}

/// Tokens a [`WordSpill`] entry holds in place; a word with more keeps
/// the rest in a buffer of the store's.
const STASHED_TOKENS: usize = 6;

/// One word's plan, as [`WordSpill`] keeps it: in place, with no buffer
/// of its own unless it has more than [`STASHED_TOKENS`] tokens.
#[derive(Debug, Clone, Copy)]
struct Stashed {
    /// The word as written ([`Plan::key`]): at most
    /// [`MAX_PLANNED_BYTES`], since longer words aren't kept.
    key: [u8; MAX_PLANNED_BYTES],
    key_len: u8,
    empty: bool,
    formed: u32,
    advance: u32,
    letter: Option<char>,
    tokens: [(Token, bool); STASHED_TOKENS],
    /// How many tokens: past [`STASHED_TOKENS`], all of them are in
    /// [`WordSpill::long`]`[more]`.
    count: u32,
    more: u32,
    /// The next entry whose key hashes the same ([`NONE`] for none).
    next: u32,
    /// Its key's hash ([`WordSpill::hash`]).
    hash: u64,
}

/// No entry.
const NONE: u32 = u32::MAX;

const NO_TOKEN: (Token, bool) = (
    Token {
        pos: 0,
        hash: 0,
        kind: Kind::Word,
    },
    false,
);

/// Plans of words displaced from the cache during one metered read
/// ([`Tokenizer::plan_spill`]): when a word finds its slot held by
/// another this read has used, the two trade places, so the slot holds
/// the latest and nothing this read has used is lost. A word goes here
/// only where its place in [`Tokenizer::kept`] is taken too.
///
/// A read with many distinct words (a file number each, say) keeps most
/// of them here, so it costs no allocation per word: entries sit in one
/// array, copied in and out, and freed entries are reused within the
/// read. The index is keyed by a hash keyed at random (std's), so no
/// choice of words makes its look-ups slow, and each look-up is charged
/// the same ([`cost::PROBED`]); words whose hashes are equal are chained,
/// compared by their bytes.
///
/// Bounded by charges already paid: every entry was charged as new in
/// this read, at least [`cost::PLAN`], so a read within the budget keeps
/// at most about `BUDGET / PLAN` words, counting [`Tokenizer::kept`]'s
/// too (checked in debug builds). [`Tokenizer::meter`] empties it at the
/// start of every read, and the meter's guard (`Unmeter`) at its end, a
/// panic included, so nothing carries over between torrents. Up to
/// [`STASH_KEPT`] entries' room is kept between reads.
#[derive(Debug, Default)]
struct WordSpill {
    keys: std::hash::RandomState,
    index: crate::hash::IdMap<u32>,
    /// In chunks of [`STASH_CHUNK`], so growing never moves them.
    entries: Vec<Vec<Stashed>>,
    free: Vec<u32>,
    /// Tokens of entries with more than [`STASHED_TOKENS`].
    long: Vec<Vec<(Token, bool)>>,
    long_free: Vec<u32>,
    /// What it asked for since it was last emptied ([`memory::take`]).
    asked: usize,
}

/// Entries of a chunk of [`WordSpill`].
const STASH_CHUNK: usize = 256;

/// Entries whose room [`WordSpill`] keeps between reads; a larger read's
/// is freed when the next starts.
const STASH_KEPT: usize = 1_024;

impl WordSpill {
    fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    fn hash(&self, word: &[u8]) -> u64 {
        use std::hash::BuildHasher;
        self.keys.hash_one(word)
    }

    /// Empties it for a new read, keeping some room.
    fn clear(&mut self) {
        if self.entries.iter().all(Vec::is_empty) {
            return;
        }
        memory::give(std::mem::take(&mut self.asked));
        self.index.clear();
        self.entries.iter_mut().for_each(Vec::clear);
        self.free.clear();
        self.long_free.clear();
        self.long_free.extend(0..self.long.len() as u32);
        if self.entries.len() * STASH_CHUNK > STASH_KEPT {
            self.entries.truncate(STASH_KEPT / STASH_CHUNK);
            self.index.shrink_to(STASH_KEPT);
            self.free.shrink_to(STASH_KEPT);
        }
        if self.long.len() > SPILL_KEPT {
            self.long.truncate(SPILL_KEPT);
            self.long.shrink_to(SPILL_KEPT);
            self.long_free.clear();
            self.long_free.extend(0..self.long.len() as u32);
        }
    }

    /// The entry holding `word`'s plan.
    fn find(&self, word: &str) -> Option<u32> {
        self.find_hashed(word, self.hash(word.as_bytes()))
    }

    fn find_hashed(&self, word: &str, h: u64) -> Option<u32> {
        let mut at = *self.index.get(&h)?;
        while at != NONE {
            let e = self.entry(at);
            if &e.key[..usize::from(e.key_len)] == word.as_bytes() {
                return Some(at);
            }
            at = e.next;
        }
        None
    }

    fn entry(&self, at: u32) -> &Stashed {
        let at = at as usize;
        &self.entries[at / STASH_CHUNK][at % STASH_CHUNK]
    }

    fn entry_mut(&mut self, at: u32) -> &mut Stashed {
        let at = at as usize;
        &mut self.entries[at / STASH_CHUNK][at % STASH_CHUNK]
    }

    /// Asks for `bytes`, to be given back when it's emptied.
    fn ask(&mut self, bytes: usize) -> bool {
        let granted = memory::take(bytes);
        if granted {
            self.asked += bytes;
        }
        granted
    }

    /// A free entry, its fields stale, or `None` without room for more.
    fn alloc(&mut self) -> Option<u32> {
        if let Some(at) = self.free.pop() {
            return Some(at);
        }
        let last = self.entries.iter().rposition(|c| !c.is_empty());
        let chunk = match last {
            Some(c) if self.entries[c].len() < STASH_CHUNK => c,
            Some(c) => c + 1,
            None => 0,
        };
        if chunk == self.entries.len() {
            // The chunk, and its entries' places in the lists of numbers
            // while they grow.
            const CHUNK: usize = STASH_CHUNK * (size_of::<Stashed>() + 6 * size_of::<u32>());
            if !self.ask(CHUNK) {
                return None;
            }
            self.entries.push(Vec::with_capacity(STASH_CHUNK));
        }
        self.entries[chunk].push(Stashed {
            key: [0; MAX_PLANNED_BYTES],
            key_len: 0,
            empty: false,
            formed: 0,
            advance: 0,
            letter: None,
            tokens: [NO_TOKEN; STASHED_TOKENS],
            count: 0,
            more: NONE,
            next: NONE,
            hash: 0,
        });
        Some((chunk * STASH_CHUNK + self.entries[chunk].len() - 1) as u32)
    }

    /// Room in the index for one more, asked for while it grows: the larger
    /// table beside the smaller one.
    fn index_room(&mut self) -> bool {
        const ENTRY: usize = size_of::<(u64, u32)>();
        if self.index.len() < self.index.capacity() {
            return true;
        }
        let old = self.index.capacity();
        self.ask(memory::table(old + 1, ENTRY))
    }

    /// Keeps a copy of `plan`, a word this read has used. Without room it
    /// isn't kept, and the read ends ([`Tokenizer::trade`]).
    fn put(&mut self, plan: &Plan) {
        self.put_hashed(plan, self.hash(plan.key.as_bytes()));
    }

    fn put_hashed(&mut self, plan: &Plan, h: u64) {
        let key = plan.key.as_bytes();
        debug_assert!(key.len() <= MAX_PLANNED_BYTES, "only short words are kept");
        if !self.index_room() {
            return;
        }
        let Some(at) = self.alloc() else {
            return;
        };
        let more = if plan.tokens.len() <= STASHED_TOKENS {
            NONE
        } else {
            let more = match self.long_free.pop() {
                Some(m) => m,
                None => {
                    self.long.push(Vec::new());
                    (self.long.len() - 1) as u32
                }
            };
            let room = self.long[more as usize].capacity();
            if room < plan.tokens.len() {
                // Its buffer, and its place in the list of them.
                const ENTRY: usize = size_of::<(Token, bool)>();
                const PLACE: usize = 3 * size_of::<Vec<(Token, bool)>>();
                if !self.ask(2 * plan.tokens.len() * ENTRY + PLACE) {
                    return;
                }
            }
            let buf = &mut self.long[more as usize];
            buf.clear();
            buf.extend_from_slice(&plan.tokens);
            more
        };
        let next = self.index.insert(h, at).unwrap_or(NONE);
        let e = self.entry_mut(at);
        e.key[..key.len()].copy_from_slice(key);
        e.key_len = key.len() as u8;
        e.empty = plan.empty;
        e.formed = plan.formed;
        e.advance = plan.advance;
        e.letter = plan.letter;
        e.count = plan.tokens.len() as u32;
        if more == NONE {
            e.tokens[..plan.tokens.len()].copy_from_slice(&plan.tokens);
        }
        e.more = more;
        e.next = next;
        e.hash = h;
    }

    /// Moves entry `at`'s plan into `plan`, reusing its buffers, as used
    /// by read `round`, and frees the entry.
    fn take(&mut self, at: u32, plan: &mut Plan, round: u32) {
        let e = &self.entries[at as usize / STASH_CHUNK][at as usize % STASH_CHUNK];
        let (next, more, h) = (e.next, e.more, e.hash);
        let key = &e.key[..usize::from(e.key_len)];
        plan.key.clear();
        plan.key
            .push_str(std::str::from_utf8(key).expect("a key copied from a str"));
        plan.empty = e.empty;
        plan.formed = e.formed;
        plan.advance = e.advance;
        plan.letter = e.letter;
        plan.round = round;
        plan.tokens.clear();
        if more == NONE {
            plan.tokens.extend_from_slice(&e.tokens[..e.count as usize]);
        } else {
            plan.tokens.extend_from_slice(&self.long[more as usize]);
            self.long_free.push(more);
        }
        // Unlink it from its hash's chain.
        let head = self.index.get_mut(&h).expect("an entry is indexed");
        if *head == at {
            if next == NONE {
                self.index.remove(&h);
            } else {
                *head = next;
            }
        } else {
            let mut prev = *head;
            while self.entry(prev).next != at {
                prev = self.entry(prev).next;
            }
            self.entry_mut(prev).next = next;
        }
        self.free.push(at);
    }
}

/// Turns text into tokens, reusing its buffers across calls.
#[derive(Debug, Default)]
pub struct Tokenizer {
    word: String,
    /// The word as the look-alike table reads it ([`alike`]), from the
    /// first character it reads differently on, and its position. It may
    /// run on where `word` ends.
    alt: String,
    alt_at: u32,
    /// Where in `alt` the word being read starts.
    alt_word: usize,
    /// It has run on over the end of a word.
    alt_ran: bool,
    /// Its first token's index.
    alt_out: usize,
    /// Words ended so far.
    words: u32,
    looks: Looks,
    /// The first reading's words where a spelling stands.
    seen: Seen,
    /// Where the spelling starts, and where it ends.
    seen_at: (i64, i64),
    plain: String,
    swapped: String,
    spelled: String,
    spelled_at: u32,
    /// The characters on their own in a row, as they're drawn, for the
    /// spelled-out word's extra tokens ([`Tokenizer::lone`]).
    drawn: Drawn,
    /// What a row's forms are made in.
    row_tokens: Vec<(Token, bool)>,
    pos: u32,
    start: usize,
    plans: Vec<Plan>,
    /// Plans of words this metered read has used, displaced from their
    /// slot by another word of the read ([`Spill`]): so no word is
    /// planned, or charged as new, twice in one torrent whatever the
    /// cache's size. Each was charged as new, so the budget bounds how
    /// many.
    plan_spill: WordSpill,
    /// The first place a displaced word is kept ([`Tokenizer::trade`]):
    /// in either of its two places ([`places`]), an entry kept while its
    /// round is this read's. [`Tokenizer::plan_spill`] holds those whose
    /// places here are both taken.
    kept: Vec<Plan>,
    /// Words this read keeps, in [`Tokenizer::kept`] and
    /// [`Tokenizer::plan_spill`] together.
    kept_words: usize,
    /// The plan of a word too long to keep.
    long: Plan,
    /// A plan's buffers, for [`Tokenizer::trade`] to exchange a word
    /// with one in [`Tokenizer::plan_spill`].
    exchange: Plan,
    /// [`paths_apart`]'s folders, kept so their buffers carry over
    /// between torrents.
    folders: [Paused; FOLDERS],
    /// Reads [`mark`]s as word breaks, as the matching before did
    /// ([`Tokenizer::splitting`]).
    split: bool,
    /// Each character's reading in non-ASCII text, cached
    /// ([`CharPlan`]); empty until the first such text.
    chars: Vec<CharPlan>,
    /// Readings of characters displaced so, as
    /// [`Tokenizer::plan_spill`].
    char_spill: Spill<u32, CharPlan>,
    /// The work done since [`Tokenizer::meter`], in units of the core's
    /// budget ([`crate::core::BUDGET`]).
    work: u64,
    /// Where reading stops: past it the rest of a text is skipped. Zero
    /// for no limit.
    limit: u64,
    /// What the caches would have cost this read had every word and
    /// character missed them, since [`Tokenizer::meter`]: charged again
    /// for a text the core reads a second time, whose caches may be cold.
    cold: u64,
    /// The metered read under way ([`Tokenizer::meter`]). Each cached word
    /// and character notes the round that last used it, so the meter
    /// charges as new whatever this read hasn't used yet in that slot, as
    /// if the caches had started it empty: the same torrent costs the
    /// same whatever the thread read before, and never less than it does.
    round: u32,
    /// A [`mark`] was read since [`Tokenizer::meter`]: the text reads
    /// differently in the earlier reading ([`splits`]).
    saw_mark: bool,
}

/// What a character on its own is ([`Tokenizer::draw`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lone {
    /// An ASCII letter.
    Letter,
    /// A letter that looks like one.
    Alike,
    /// A digit that stands for one.
    Digit,
    /// A sign that does, which is no word.
    Sign,
}

/// A row of characters on their own ([`Tokenizer::lone`]).
#[derive(Debug, Default, Clone)]
struct Drawn {
    /// Letters, and digits that stand for one ([`leet`]), as they're drawn.
    text: String,
    /// The same as the first reading has them.
    read: String,
    /// The first one's position.
    at: u32,
    /// How many are letters in the text itself.
    letters: u32,
    /// The position a word that starts with each has, and one that ends
    /// with it: a sign is no word, and takes none of its own.
    places: Vec<(u32, u32)>,
    /// How many are words.
    words: u32,
    /// Which are signs, a bit each: only as many as a row that's read has.
    signs: u64,
    /// One of them isn't an ASCII letter: the row says more than
    /// [`Tokenizer::spelled`].
    other: bool,
}

impl Drawn {
    /// Whether the characters in `range` spell a number ([`numbered`]), with
    /// the signs among them or without, and what finding out costs.
    fn numbered(&self, range: std::ops::Range<usize>) -> (bool, u64) {
        let text = &self.text.as_bytes()[range.clone()];
        let once = cost::NUMBERED + text.len() as u64 * cost::NUMBERED_BYTE;
        if numbered(text) {
            return (true, once);
        }
        let mut without = [0; MAX_PLANNED_BYTES];
        let mut n = 0;
        for (i, b) in range.zip(text) {
            if self.signs >> i & 1 == 0 {
                without[n] = *b;
                n += 1;
            }
        }
        match n < text.len() {
            true => (numbered(&without[..n]), 2 * once),
            false => (false, once),
        }
    }
}

/// Words by their position, each found without a search.
#[derive(Debug, Default)]
struct Seen {
    /// The first position with a word.
    low: u32,
    /// Where each position's words start in `hashes`, from `low` on, and
    /// where the last one's end.
    starts: Vec<u32>,
    hashes: Vec<u64>,
}

impl Seen {
    /// Keeps the words of `tokens`, but for the extra ones, in place of
    /// those kept.
    fn fill(&mut self, tokens: &[Token]) {
        let words = || tokens.iter().filter(|t| !t.extra());
        self.starts.clear();
        self.hashes.clear();
        let (Some(low), Some(high)) = (words().map(|t| t.pos).min(), words().map(|t| t.pos).max())
        else {
            return;
        };
        self.low = low;
        let at = |t: &Token| (t.pos - low) as usize;
        // How many each has, one place further on: then where each starts,
        // which moves on to where it ends as its words go in.
        self.starts.resize((high - low) as usize + 3, 0);
        words().for_each(|t| self.starts[at(t) + 2] += 1);
        for i in 2..self.starts.len() {
            self.starts[i] += self.starts[i - 1];
        }
        self.hashes.resize(words().count(), 0);
        for t in words() {
            let start = &mut self.starts[at(t) + 1];
            self.hashes[*start as usize] = t.hash;
            *start += 1;
        }
    }

    /// The words at position `pos`.
    fn at(&self, pos: i64) -> &[u64] {
        let i = usize::try_from(pos - i64::from(self.low)).ok();
        match i.and_then(|i| self.starts.get(i..i.checked_add(2)?)) {
            Some(&[start, end]) => &self.hashes[start as usize..end as usize],
            _ => &[],
        }
    }
}

/// Where the word being read stands with its look-alike spelling.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Looks {
    /// Nothing in it reads differently.
    #[default]
    Same,
    /// It does, and all of it is ASCII so far ([`Tokenizer::alt`]).
    Differ,
    /// It holds a letter that looks like none in ASCII: no spelling.
    Mixed,
}

/// Characters [`Tokenizer`] caches the reading of: a script's block fits
/// without two characters sharing a slot.
const CHARS: usize = 2048;

/// What one character of non-ASCII text does to the word being read, once
/// decomposed, mapped and lowercased ([`plan_char`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// A letter or digit: it goes on the word.
    Push(char),
    /// `@` or `$`: it goes on a word already started, or ends one.
    At(char),
    /// Ends the word.
    End,
    /// A [`mark`]: a word break in the earlier reading, nothing in the
    /// joined one.
    Mark,
}

impl Op {
    fn of(c: char) -> Op {
        if c.is_alphanumeric() {
            Op::Push(c)
        } else if matches!(c, '@' | '$') {
            Op::At(c)
        } else {
            Op::End
        }
    }
}

/// One character's [`Op`]s, cached by the character.
#[derive(Debug, Clone)]
struct CharPlan {
    /// The character, or `u32::MAX` for an empty slot.
    key: u32,
    ops: Vec<Op>,
    /// What it does to [`Tokenizer::alt`], where that differs from `ops`.
    alt: Option<Vec<Op>>,
    /// Characters in its decomposition.
    decomposed: u64,
    /// A [`mark`]: the earlier reading reads it as a word break.
    mark: bool,
    /// The metered read that last used it ([`Tokenizer::round`]).
    round: u32,
}

impl Default for CharPlan {
    fn default() -> CharPlan {
        CharPlan {
            key: u32::MAX,
            ops: Vec::new(),
            alt: None,
            decomposed: 0,
            mark: false,
            round: 0,
        }
    }
}

/// `c`'s [`Op`]s into `ops`, and how many characters its compatibility
/// decomposition has. Decomposing a text reorders only runs of combining
/// marks, which are dropped, so a text's reading is its characters' in a
/// row (`every_reordered_character_is_a_combining_mark`).
fn plan_char(c: char, ops: &mut Vec<Op>) -> usize {
    ops.clear();
    let mut n = 0;
    for d in std::iter::once(c).nfkd() {
        n += 1;
        if is_combining_mark(d) {
            continue;
        }
        if ignored(d) {
            if mark(d) {
                ops.push(Op::Mark);
            }
            continue;
        }
        let d = match confusable(d) {
            'ß' => 's',
            d => d,
        };
        if d.is_alphanumeric() {
            for l in d.to_lowercase() {
                ops.push(Op::of(confusable(l)));
            }
        } else {
            ops.push(Op::of(d));
        }
    }
    n
}

/// `c`'s [`Op`]s where it's read as the ASCII it looks like (UTS #39), a
/// decimal digit of another script as its value, or `None` where that's
/// what `ops` ([`plan_char`], for a decomposition of `decomposed`
/// characters) does already.
fn alike(c: char, ops: &[Op], decomposed: u64) -> Option<Vec<Op>> {
    let listed = |d: char| {
        let looks = confusables::LOOKS.binary_search_by_key(&d, |e| e.0).ok();
        let zero = confusables::ZEROS.partition_point(|z| *z <= d);
        let value = zero
            .checked_sub(1)
            .map(|i| d as u32 - confusables::ZEROS[i] as u32)
            .filter(|v| *v < 10);
        (value, looks)
    };
    let nothing = |d: char| d.is_ascii() || listed(d) == (None, None);
    // Most characters are their own decomposition and look like nothing,
    // in lowercase either.
    if !extras_on(Extras::Words)
        || c.is_ascii()
        || decomposed == 1
            && nothing(c)
            && ops
                .iter()
                .all(|o| !matches!(o, Op::Push(l) if !nothing(*l)))
    {
        return None;
    }
    let ascii = |d: char, alt: &mut Vec<Op>| {
        match listed(d) {
            (Some(v), _) => alt.push(Op::Push(char::from(b'0' + v as u8))),
            (_, Some(i)) => alt.extend(confusables::LOOKS[i].1.chars().map(Op::Push)),
            _ => return false,
        }
        true
    };
    let mut alt = Vec::new();
    let mut one = Vec::new();
    for d in std::iter::once(c).nfkd() {
        if ascii(d, &mut alt) {
            continue;
        }
        // A capital reads as its lowercase does.
        plan_char(d, &mut one);
        for op in &one {
            if !matches!(op, Op::Push(l) if ascii(*l, &mut alt)) {
                alt.push(*op);
            }
        }
    }
    // A character listed itself whose parts aren't ASCII letters or digits.
    let has = |ascii: bool| {
        alt.iter()
            .any(|o| matches!(o, Op::Push(l) if l.is_ascii() == ascii))
    };
    if has(false) || !has(true) {
        let mut own = Vec::new();
        if ascii(c, &mut own) {
            alt = own;
        }
    }
    (alt != ops).then_some(alt)
}

/// Units of work ([`Tokenizer::meter`]), each about a nanosecond on the
/// reference runner, measured on the costliest input of each kind
/// (`budget_worst_case` in `tests/props.rs`).
mod cost {
    /// A byte of ASCII text.
    pub const BYTE: u64 = 1;
    /// A word whose plan is cached.
    pub const WORD: u64 = 14;
    /// A word planned anew, plus [`PLANNED_BYTE`] per byte.
    pub const PLAN: u64 = 160;
    pub const PLANNED_BYTE: u64 = 4;
    /// Each token of a word new to the read: its first look-ups, which
    /// later reads of the same word find cached.
    pub const PLANNED_TOKEN: u64 = 48;
    /// A word's look-alike spelling ([`super::Looks`]), on top of what
    /// reading it as a word costs.
    pub const LOOKS: u64 = 300;
    /// A byte of a word's extra forms ([`super::extra_forms`]).
    pub const FORMED_BYTE: u64 = 10;
    /// A spelled-out run's token.
    pub const SPELLED: u64 = 40;
    /// A row of characters on their own read as a word, on top of its
    /// bytes ([`super::Tokenizer::row_word`]).
    pub const DRAWN: u64 = 80;
    /// A character put on such a row.
    pub const DRAWN_BYTE: u64 = 4;
    /// Finding out whether a row spells a number ([`super::numbered`]), plus
    /// [`NUMBERED_BYTE`] per byte.
    pub const NUMBERED: u64 = 40;
    pub const NUMBERED_BYTE: u64 = 8;
    /// A character of non-ASCII text whose reading is cached, plus
    /// [`OP`] per [`super::Op`].
    pub const CHAR: u64 = 6;
    pub const OP: u64 = 2;
    /// A character read anew, plus [`DECOMPOSED`] per character of its
    /// decomposition.
    pub const CHAR_PLAN: u64 = 220;
    pub const DECOMPOSED: u64 = 90;
    /// A token copied or looked at again.
    pub const TOKEN: u64 = 6;
    /// A word or character whose slot another of the same read holds,
    /// looked up among those displaced ([`super::Spill`]) and traded for
    /// it, on top of [`BYTE`] per byte of a word to hash and compare it.
    pub const PROBED: u64 = 90;
    /// A [`super::mark`] in the joined reading: what ending a word there
    /// costs the earlier reading.
    pub const MARK: u64 = WORD + PLAN + 2 * PLANNED_TOKEN + SPELLED;
    /// A file path, plus [`SEGMENT`] per segment and a unit per
    /// [`COMPARED`] bytes of it (its folder is compared with the ones
    /// remembered).
    pub const FILE: u64 = 40;
    pub const SEGMENT: u64 = 8;
    pub const COMPARED: u64 = 16;
}

/// Units of the core's work budget a file costs, however short its path.
pub(crate) const FILE_UNITS: u64 = cost::FILE;

/// The least a metered read of one path costs ([`read_whole`]): the file,
/// each segment, its bytes compared with the folders remembered, and its
/// name read (a byte costs at least a unit). Its folders may be read
/// once for many files, so they count only as compared.
pub(crate) fn least_path_cost(path: &[String]) -> u64 {
    let bytes: usize = path.iter().map(String::len).sum();
    let name = path.last().map_or(0, String::len);
    cost::FILE
        + path.len() as u64 * cost::SEGMENT
        + bytes as u64 / cost::COMPARED
        + name as u64 * cost::BYTE
}

impl Tokenizer {
    /// A tokenizer that reads [`mark`]s as word breaks: the earlier
    /// reading, kept for texts that hold one ([`splits`]).
    pub(crate) fn splitting() -> Tokenizer {
        Tokenizer {
            split: true,
            ..Tokenizer::default()
        }
    }

    /// Appends the tokens of `text` to `out`, positions starting at 0.
    pub fn text(&mut self, text: &str, out: &mut Vec<Token>) {
        self.begin(out.len(), 0);
        self.segment(text, out);
    }

    /// Appends the tokens of a file path: one text, segments in a row.
    pub fn path<S: AsRef<str>>(&mut self, segments: &[S], out: &mut Vec<Token>) {
        self.continue_path(segments, out, out.len(), 0);
    }

    /// Continues a path whose first tokens are already in `out` from
    /// index `start`, the next word at position `pos` (see
    /// [`Tokenizer::pos`]).
    pub fn continue_path<S: AsRef<str>>(
        &mut self,
        segments: &[S],
        out: &mut Vec<Token>,
        start: usize,
        pos: u32,
    ) {
        self.begin(start, pos);
        for s in segments {
            self.segment(s.as_ref(), out);
        }
    }

    /// The position the next word would take.
    pub fn pos(&self) -> u32 {
        self.pos
    }

    fn begin(&mut self, start: usize, pos: u32) {
        self.pos = pos;
        self.start = start;
        self.word.clear();
        self.alt.clear();
        self.looks = Looks::Same;
        self.spelled.clear();
        self.drawn.text.clear();
    }

    /// A segment ends its last word and any spelled-out run.
    fn segment(&mut self, text: &str, out: &mut Vec<Token>) {
        self.feed(text, out);
        self.flush_spelled(out);
    }

    fn room(&self, out: &[Token]) -> bool {
        out.len() - self.start < MAX_TOKENS
    }

    fn feed(&mut self, text: &str, out: &mut Vec<Token>) {
        if self.over() {
            return;
        }
        if text.is_ascii() {
            self.work += text.len() as u64 * cost::BYTE;
            // A word starts at a letter or digit (the word is empty there,
            // so `@` and `$` can't start one) and takes `@` and `$` after.
            // Anything else ends it, as an [`Op::End`] does in other text.
            let bytes = text.as_bytes();
            let (mut i, mut row) = (0, 0);
            while i < bytes.len() {
                if WORD[bytes[i] as usize] != START {
                    i += 1;
                    continue;
                }
                let mut j = i + 1;
                while j < bytes.len() && WORD[bytes[j] as usize] != 0 {
                    j += 1;
                }
                if j - i == 1
                    && i >= row
                    && stands_for_a_letter(bytes[i])
                    && !between_words(bytes, i)
                {
                    let (end, read) = short_row(bytes, i);
                    self.work += read as u64 * cost::BYTE;
                    row = end.unwrap_or_else(|| self.row(bytes, i, out));
                }
                self.emit(&text[i..j], out);
                if self.over() {
                    return;
                }
                i = j;
            }
        } else {
            if self.chars.is_empty() {
                self.chars.resize_with(CHARS, CharPlan::default);
            }
            for c in text.chars() {
                let slot = c as usize % CHARS;
                let metered = self.limit != 0;
                // Between words, for a character this read has met and found
                // in its slot: it's charged as below, and changes nothing.
                if self.word.is_empty()
                    && self.looks == Looks::Same
                    && c.is_ascii()
                    && c != '/'
                    && (WORD[c as usize] == 0
                        || matches!(c, '@' | '$') && self.drawn.text.len() > MAX_PLANNED_BYTES)
                    && self.chars[slot].key == c as u32
                    && (!metered || self.chars[slot].round == self.round)
                {
                    let plan = &self.chars[slot];
                    self.work += cost::CHAR + plan.ops.len() as u64 * cost::OP;
                    if metered {
                        self.cold += cost::CHAR_PLAN + plan.decomposed * cost::DECOMPOSED;
                    }
                    if self.over() {
                        return;
                    }
                    continue;
                }
                let fresh = if self.chars[slot].key == c as u32 {
                    metered && self.chars[slot].round != self.round
                } else if metered && self.chars[slot].round == self.round {
                    // Another character this read uses holds the slot: they
                    // trade places, the other kept for the read.
                    self.work += cost::PROBED;
                    let (plan, fresh) = match self.char_spill.map.remove(&(c as u32)) {
                        Some(plan) => (plan, false),
                        None => {
                            let mut plan = self.char_spill.spare.pop().unwrap_or_default();
                            plan.ops.clear();
                            plan.decomposed = plan_char(c, &mut plan.ops) as u64;
                            plan.alt = alike(c, &plan.ops, plan.decomposed);
                            plan.mark = mark(c);
                            plan.key = c as u32;
                            (plan, true)
                        }
                    };
                    let held = std::mem::replace(&mut self.chars[slot], plan);
                    if self.char_spill.room() {
                        self.char_spill.map.insert(held.key, held);
                    } else {
                        self.cut();
                    }
                    debug_assert!(
                        self.char_spill.map.len() as u64 * cost::CHAR_PLAN <= self.work,
                        "each kept character was charged as new"
                    );
                    fresh
                } else {
                    let plan = &mut self.chars[slot];
                    // The key last: a slot is never matched before its
                    // plan is made.
                    plan.key = u32::MAX;
                    plan.round = 0;
                    plan.decomposed = plan_char(c, &mut plan.ops) as u64;
                    plan.alt = alike(c, &plan.ops, plan.decomposed);
                    plan.mark = mark(c);
                    plan.key = c as u32;
                    metered
                };
                // New to this read unless this read used it already.
                if fresh {
                    self.chars[slot].round = self.round;
                }
                self.saw_mark |= self.chars[slot].mark;
                // Twice for one with a look-alike, which is worked out as well.
                let planned = (cost::CHAR_PLAN + self.chars[slot].decomposed * cost::DECOMPOSED)
                    * (1 + u64::from(self.chars[slot].alt.is_some()));
                if metered {
                    self.cold += planned;
                    if fresh {
                        self.work += planned;
                    }
                }
                let (n, words) = (self.chars[slot].ops.len(), self.words);
                self.work += cost::CHAR + n as u64 * cost::OP;
                let other = self.chars[slot].alt.is_some();
                if other && self.looks == Looks::Same {
                    self.start_alt(out);
                }
                for i in 0..n {
                    let op = self.chars[slot].ops[i];
                    match op {
                        Op::Push(c) => self.word.push(c),
                        Op::At(c) if !self.word.is_empty() => self.word.push(c),
                        Op::At(_) | Op::End => {
                            self.end_word(out);
                            self.sign(c, op, slot, out);
                        }
                        Op::Mark if self.split => self.end_word(out),
                        // The earlier reading ends a word here: what that
                        // costs counts here too, on top of its own meter.
                        Op::Mark => self.work += cost::MARK,
                    }
                    // Read alike, step by step.
                    if !other && self.looks == Looks::Differ {
                        self.work += cost::OP;
                        self.feed_alt(op, out);
                    }
                }
                if other && self.looks == Looks::Differ {
                    let alt = self.chars[slot].alt.take().expect("read another way");
                    self.work += cost::CHAR + alt.len() as u64 * cost::OP;
                    for op in &alt {
                        if self.looks == Looks::Differ {
                            self.feed_alt(*op, out);
                        }
                    }
                    self.chars[slot].alt = Some(alt);
                    // It runs on over the end of a word, or from before one.
                    if self.word.is_empty() || self.words != words {
                        self.alt_ran = true;
                        if self.word.is_empty() {
                            self.alt_word = self.alt.len();
                        }
                    }
                }
                if self.over() {
                    return;
                }
            }
        }
        self.end_word(out);
        self.end_alt(out);
        self.flush_drawn(out);
    }

    /// Starts counting the work done ([`cost`]), from zero, and stops
    /// reading once it passes `limit` (zero for no limit): every text
    /// after reads as nothing, and [`Tokenizer::over`] says so.
    pub(crate) fn meter(&mut self, limit: u64) {
        self.work = 0;
        self.cold = 0;
        self.limit = limit;
        self.saw_mark = false;
        self.char_spill.clear();
        self.plan_spill.clear();
        self.kept_words = 0;
        if limit != 0 {
            // A new round: every slot of the meter's view reads as empty
            // (round 0 is never one).
            self.round = self.round.checked_add(1).unwrap_or_else(|| {
                self.plans.iter_mut().for_each(|p| p.round = 0);
                self.kept.iter_mut().for_each(|p| p.round = 0);
                self.chars.iter_mut().for_each(|c| c.round = 0);
                1
            });
        }
    }

    /// Whether the work passed the limit [`Tokenizer::meter`] set.
    pub(crate) fn over(&self) -> bool {
        self.limit != 0 && self.work > self.limit
    }

    /// The work counted since [`Tokenizer::meter`].
    pub(crate) fn work(&self) -> u64 {
        self.work
    }

    /// A token was dropped at [`MAX_TOKENS`]: a metered read is past its
    /// limit, so it's never taken for the whole text.
    fn cut(&mut self) {
        if self.limit != 0 {
            self.work = self.work.max(self.limit + 1);
        }
    }

    /// Counts `tokens` tokens copied or looked at again outside the
    /// tokenizer, for the same limit.
    pub(crate) fn charge(&mut self, tokens: usize) {
        self.work += tokens as u64 * cost::TOKEN;
    }

    /// Emits the word's tokens: its parts, its whole form if it split,
    /// its letter-for-number reading, and joins spelled-out letters.
    fn end_word(&mut self, out: &mut Vec<Token>) {
        // Between words, which most of them are.
        if self.word.is_empty() {
            self.words = self.words.wrapping_add(1);
            if self.looks == Looks::Mixed {
                self.looks = Looks::Same;
            }
            return;
        }
        let word = std::mem::take(&mut self.word);
        if !word.is_empty() {
            let alt = std::mem::take(&mut self.alt);
            let drawn = match self.looks {
                Looks::Differ if alt.len() > self.alt_word => &alt[self.alt_word..],
                _ => &word,
            };
            if drawn.len() == 1 && drawn != word {
                let drawn = drawn.as_bytes()[0];
                let read = match *word.as_bytes() {
                    [b] if b.is_ascii_alphabetic() => b,
                    _ => drawn,
                };
                self.draw_as(drawn, read, Lone::Alike, out);
            } else {
                self.lone(&word, out);
            }
            self.alt = alt;
        }
        let from = (self.pos, out.len());
        self.emit(&word, out);
        self.words = self.words.wrapping_add(1);
        // The word by itself, where its spelling differs: `alt` may run on.
        if self.looks == Looks::Differ && !word.is_empty() {
            let alt = std::mem::take(&mut self.alt);
            if alt[self.alt_word..] != *word {
                self.emit_alt(&alt[self.alt_word..], from, out);
            }
            self.alt_word = alt.len();
            self.alt = alt;
        }
        self.word = word;
        if self.looks == Looks::Mixed {
            self.looks = Looks::Same;
        }
        self.word.clear();
        if self.word.capacity() > MAX_PLANNED_BYTES * 4 {
            self.word = String::new();
        }
    }

    /// The word being read has a character that looks like ASCII: its
    /// look-alike spelling starts as the word did, or never if that isn't
    /// ASCII.
    fn start_alt(&mut self, out: &[Token]) {
        self.work += self.word.len() as u64 * cost::BYTE;
        if self.word.is_ascii() {
            self.alt.clear();
            self.alt.push_str(&self.word);
            self.alt_at = self.pos;
            (self.alt_word, self.alt_ran, self.alt_out) = (0, false, out.len());
            self.looks = Looks::Differ;
        } else {
            self.looks = Looks::Mixed;
        }
    }

    /// Adds a step to the look-alike spelling, or ends it there.
    #[inline]
    fn feed_alt(&mut self, op: Op, out: &mut Vec<Token>) {
        match op {
            Op::Push(c) if !c.is_ascii() => self.looks = Looks::Mixed,
            Op::Push(c) => self.alt.push(c),
            Op::At(c) if !self.alt.is_empty() => self.alt.push(c),
            Op::Mark if !self.split => {}
            Op::At(_) | Op::End | Op::Mark => self.end_alt(out),
        }
    }

    /// Ends the look-alike spelling, if there is one: its tokens as extra
    /// ones, where it ran on over the end of a word. Each word's own are
    /// there already ([`Tokenizer::end_word`]).
    #[inline]
    fn end_alt(&mut self, out: &mut Vec<Token>) {
        if self.looks != Looks::Differ {
            return;
        }
        let alt = std::mem::take(&mut self.alt);
        if self.alt_ran {
            self.emit_alt(&alt, (self.alt_at, self.alt_out), out);
        }
        self.alt = alt;
        self.looks = Looks::Same;
        if self.alt.capacity() > MAX_PLANNED_BYTES * 4 {
            self.alt = String::new();
        }
    }

    /// Emits a look-alike spelling of what was read from position `first`
    /// on, whose tokens start at `out[at]`: from there, and where it splits
    /// into more or fewer words, up to the same end too, so the words on
    /// either side stay next to it. A word the first reading has at either
    /// place is no extra.
    fn emit_alt(&mut self, alt: &str, (first, at): (u32, usize), out: &mut Vec<Token>) {
        let there = &out[at..];
        self.work += cost::LOOKS + there.len() as u64 * cost::TOKEN;
        self.seen.fill(there);
        let first = i64::from(first);
        let end = i64::from(self.pos);
        self.seen_at = (first, end);
        let advance = i64::from(self.emit_at::<true>(alt, first, out));
        if advance != 0 && first + advance != end {
            self.emit_at::<true>(alt, end - advance, out);
        }
        if advance == 0 || !extras_on(Extras::Spelled) {
            return;
        }
        // From where it starts to where it ends, whatever stands between.
        for (from, to, hash) in whole_age_words(alt) {
            let start = first + i64::from(part_of(alt, from));
            // Before the text's start only where a number of the spelling's
            // own follows, which is after it there.
            let last = match end - advance + i64::from(part_of(alt, to)) {
                last if last < 0 => first + i64::from(part_of(alt, to)),
                last => last,
            };
            if let (Ok(start), Ok(last)) = (u32::try_from(start), u32::try_from(last)) {
                if self.room(out) {
                    out.push(Token::age_word(hash, start, last));
                } else {
                    self.cut();
                }
            }
        }
    }

    /// [`Tokenizer::end_word`] for `word`, lowercase or ASCII in any case.
    /// Words repeat across a torrent's file names, so each word's tokens
    /// are planned once and replayed.
    fn emit(&mut self, word: &str, out: &mut Vec<Token>) {
        self.emit_at::<false>(word, i64::from(self.pos), out);
    }

    /// [`Tokenizer::emit`] at `first`, or, for a look-alike spelling
    /// (`ALT`), the word's tokens as extra ones there: the text's own
    /// words and runs go on as they were, and one the first reading has at
    /// either place ([`Tokenizer::seen`]) isn't repeated. Returns how many positions the
    /// word takes, zero where it isn't read.
    fn emit_at<const ALT: bool>(&mut self, word: &str, first: i64, out: &mut Vec<Token>) -> u32 {
        if word.is_empty() || self.over() {
            return 0;
        }
        if !self.room(out) {
            self.cut();
            return 0;
        }
        self.work += cost::WORD;
        if self.plans.len() < PLANS {
            self.plans.resize_with(PLANS, Plan::default);
        }
        let metered = self.limit != 0;
        // Long words (hashes, junk) aren't kept.
        let plan = if word.len() <= MAX_PLANNED_BYTES {
            let at = slot(word);
            if self.plans[at].key.as_bytes() != word.as_bytes() {
                if metered && self.plans[at].round == self.round {
                    // Another word this read uses holds the slot: they
                    // trade places, the other kept for the read.
                    self.trade(at, word);
                } else {
                    let plan = &mut self.plans[at];
                    // The key last: a plan is never found before it's
                    // made, even if making it was cut short.
                    plan.round = 0;
                    plan.key.clear();
                    plan.word.clear();
                    plan.word.push_str(word);
                    plan.word.make_ascii_lowercase();
                    make_plan(plan, u32::MAX, &mut self.plain, &mut self.swapped);
                    plan.key.push_str(word);
                }
            }
            let plan = &mut self.plans[at];
            // Its key is this word: new to this read unless this read
            // used it already.
            if metered && plan.round != self.round {
                plan.round = self.round;
                self.work += cost::PLAN
                    + word.len() as u64 * cost::PLANNED_BYTE
                    + u64::from(plan.formed) * cost::FORMED_BYTE
                    + plan.tokens.len() as u64 * cost::PLANNED_TOKEN;
            }
            plan
        } else {
            // Charged before it's planned, so a word past the budget is
            // never planned in a metered read.
            self.work += cost::PLAN + word.len() as u64 * cost::PLANNED_BYTE;
            if self.over() {
                return 0;
            }
            // The bytes its forms may take: what's left of the budget.
            let most = match self.limit {
                0 => u32::MAX,
                limit => u32::try_from((limit - self.work) / cost::FORMED_BYTE).unwrap_or(u32::MAX),
            };
            let plan = &mut self.long;
            plan.word.clear();
            plan.word.push_str(word);
            plan.word.make_ascii_lowercase();
            make_plan(plan, most, &mut self.plain, &mut self.swapped);
            self.work += plan.tokens.len() as u64 * cost::PLANNED_TOKEN
                + u64::from(plan.formed) * cost::FORMED_BYTE;
            // `Tokenizer::over`, on the fields: the plan is borrowed.
            if self.limit != 0 && self.work > self.limit {
                self.release_long();
                return 0;
            }
            &mut self.long
        };
        if metered {
            self.cold += cost::PLAN
                + word.len() as u64 * cost::PLANNED_BYTE
                + u64::from(plan.formed) * cost::FORMED_BYTE
                + plan.tokens.len() as u64 * cost::PLANNED_TOKEN;
        }
        if plan.empty {
            if word.len() > MAX_PLANNED_BYTES {
                self.release_long();
            }
            return 0;
        }
        // Each token is looked at again once read (its flags, the
        // signals).
        self.work += plan.tokens.len() as u64 * cost::TOKEN;
        // No more than the cap leaves room for, and the one token kept
        // past it (a hash's).
        out.reserve(
            plan.tokens
                .len()
                .min(MAX_TOKENS.saturating_sub(out.len() - self.start) + 1),
        );
        let mut cut = false;
        let advance = plan.advance;
        // Whether the first reading has the word where the spelling does,
        // counted from its start or from its end.
        let (seen, (from, to)) = (&self.seen, self.seen_at);
        let has = |t: &Token| {
            if !extras_on(Extras::All) {
                return seen.hashes.contains(&t.hash);
            }
            [from, to - i64::from(advance)]
                .iter()
                .any(|at| seen.at(at + i64::from(t.pos)).contains(&t.hash))
        };
        for (t, guarded) in &plan.tokens {
            if !guarded || out.len() - self.start < MAX_TOKENS {
                let Ok(pos) = u32::try_from(first + i64::from(t.pos)) else {
                    continue;
                };
                // `emit_alt` finds the ends itself.
                if ALT && (matches!(t.kind, Kind::ExtraEnd(_)) || has(t)) {
                    continue;
                }
                let t = Token { pos, ..*t };
                out.push(if ALT { t.as_extra() } else { t });
            } else {
                cut = true;
            }
        }
        // `Tokenizer::cut`, on the fields: the plan is still borrowed.
        if cut && self.limit != 0 {
            self.work = self.work.max(self.limit + 1);
        }
        if ALT {
            if word.len() > MAX_PLANNED_BYTES {
                self.release_long();
            }
            return advance;
        }
        self.pos += advance;
        match plan.letter {
            Some(c) => {
                if self.spelled.is_empty() {
                    self.spelled_at = first as u32;
                }
                self.spelled.push(c);
            }
            None => self.flush_spelled(out),
        }
        if word.len() > MAX_PLANNED_BYTES {
            self.release_long();
        }
        advance
    }

    /// Lets go of a long word's buffers once it's read, so a thread
    /// doesn't keep them: its plan, and the scratch text it was planned in.
    fn release_long(&mut self) {
        const KEEP: usize = MAX_PLANNED_BYTES * 4;
        if self.long.tokens.capacity() > KEEP {
            self.long.tokens = Vec::new();
        }
        for s in [&mut self.long.word, &mut self.plain, &mut self.swapped] {
            if s.capacity() > KEEP {
                *s = String::new();
            }
        }
    }

    /// [`Tokenizer::emit`]'s trade: `word` takes slot `at` from another
    /// word this read has used, which is kept for the read: in its place
    /// in [`Tokenizer::kept`], or in [`Tokenizer::plan_spill`] where that
    /// is taken. `word`'s plan comes back from where it was kept, or is
    /// made anew; one made anew is left for `emit` to charge, its round
    /// not yet this read's. Plans move by swapping in place, or are copied
    /// in and out of the store, so a trade allocates nothing once the
    /// buffers have grown, and hashes no more than the word's bytes unless
    /// both places are taken.
    #[cold]
    #[inline(never)]
    fn trade(&mut self, at: usize, word: &str) {
        self.work += cost::PROBED + word.len() as u64 * cost::BYTE;
        if self.kept.len() < KEPT {
            self.kept.resize_with(KEPT, Plan::default);
        }
        let round = self.round;
        let held = |p: &Plan| p.round == round && p.key == word;
        let w2 = places(word).into_iter().find(|&w| held(&self.kept[w]));
        if let Some(w2) = w2 {
            // Kept in one of its places: the two trade, and the one
            // displaced moves to one of its own.
            std::mem::swap(&mut self.plans[at], &mut self.kept[w2]);
            self.keep_from(w2);
            return;
        }
        let back = if self.plan_spill.is_empty() {
            None
        } else {
            self.plan_spill.find(word)
        };
        match back {
            Some(from) => {
                // Kept in the store: it comes back, and the one displaced
                // is kept in its place, or in the store where that is
                // taken.
                if let Some(to) = self.free_place(&self.plans[at].key) {
                    std::mem::swap(&mut self.plans[at], &mut self.kept[to]);
                    self.plan_spill.take(from, &mut self.plans[at], round);
                } else {
                    self.plan_spill.take(from, &mut self.exchange, round);
                    self.plan_spill.put(&self.plans[at]);
                    std::mem::swap(&mut self.plans[at], &mut self.exchange);
                }
            }
            None => {
                // New to this read: the one displaced is kept, and the
                // slot's buffer is planned for `word`.
                if let Some(h2) = self.free_place(&self.plans[at].key) {
                    std::mem::swap(&mut self.plans[at], &mut self.kept[h2]);
                } else {
                    self.plan_spill.put(&self.plans[at]);
                }
                self.kept_words += 1;
                let plan = &mut self.plans[at];
                plan.round = 0;
                plan.key.clear();
                plan.word.clear();
                plan.word.push_str(word);
                plan.word.make_ascii_lowercase();
                make_plan(plan, u32::MAX, &mut self.plain, &mut self.swapped);
                plan.key.push_str(word);
            }
        }
        debug_assert!(
            self.kept_words as u64 * cost::PLAN <= self.work,
            "each kept word was charged as new"
        );
        if memory::stopped() {
            self.cut();
        }
    }

    /// Moves the plan at `kept[from]`, a word this read keeps, to one of
    /// its own places, or to [`Tokenizer::plan_spill`] where both are
    /// taken; `kept[from]` is left free. It stays where it is if that's
    /// one of them.
    fn keep_from(&mut self, from: usize) {
        if places(&self.kept[from].key).contains(&from) {
            return;
        }
        if let Some(to) = self.free_place(&self.kept[from].key) {
            self.kept.swap(from, to);
        } else {
            self.plan_spill.put(&self.kept[from]);
        }
        self.kept[from].round = 0;
    }

    /// One of `key`'s places in [`Tokenizer::kept`] that this read isn't
    /// using, if either is free.
    fn free_place(&self, key: &str) -> Option<usize> {
        places(key)
            .into_iter()
            .find(|&p| self.kept[p].round != self.round)
    }

    /// Reads the row of characters on their own in ASCII text that starts
    /// with the word at `i`, one of a single character. A `/` ends the row,
    /// so each part of a path reads the same by itself. Returns where the
    /// row ends.
    #[inline(never)]
    fn row(&mut self, text: &[u8], i: usize, out: &mut Vec<Token>) -> usize {
        let word = |at: usize| text.get(at).map_or(0, |b| WORD[usize::from(*b)]);
        let sign = |b: u8| match b {
            b'@' => Some(b'a'),
            b'$' => Some(b's'),
            _ => None,
        };
        // Most have none next to them. A sign before it is on its own
        // where another character parts it from the word before.
        let gap = (0..i)
            .rev()
            .take_while(|&k| word(k) != START && text[k] != b'/');
        let mut from = gap.last().unwrap_or(i);
        if from > 0 && word(from - 1) == START {
            while word(from) == 1 {
                from += 1;
            }
        }
        for b in text[from..i].iter().filter_map(|b| sign(*b)) {
            self.draw(b, Lone::Sign, out);
            // Too long already, whatever follows.
            if self.drawn.text.len() > MAX_PLANNED_BYTES {
                break;
            }
        }
        let mut at = i;
        loop {
            let b = text[at];
            // A longer word, or a digit that stands for no letter.
            if word(at + 1) != 0 || !stands_for_a_letter(b) {
                break;
            }
            // Once it's too long to be read, only its end matters.
            if self.drawn.text.len() <= MAX_PLANNED_BYTES {
                self.lone(std::str::from_utf8(&[b]).expect("ASCII"), out);
            }
            at += 1;
            while at < text.len() && word(at) != START && text[at] != b'/' {
                if let Some(b) = sign(text[at]) {
                    self.draw(b, Lone::Sign, out);
                }
                at += 1;
            }
            if word(at) != START {
                break;
            }
        }
        self.flush_drawn(out);
        // What's before it is read twice, and both on top of the text itself.
        self.work += (2 * (i - from) + at - i) as u64 * cost::BYTE;
        at.max(i + 1)
    }

    /// Reads `word`, the next one, into the row of characters on their own:
    /// a letter, or a digit that stands for one, goes on it, and anything
    /// else ends it.
    #[inline]
    fn lone(&mut self, word: &str, out: &mut Vec<Token>) {
        match *word.as_bytes() {
            [b] if b.is_ascii_alphabetic() => {
                self.draw(b.to_ascii_lowercase(), Lone::Letter, out);
            }
            [b] if leet(char::from(b)).is_some() => self.draw(b, Lone::Digit, out),
            _ => self.flush_drawn(out),
        }
    }

    /// What [`Tokenizer::row`] does between words, for `c`, in `slot`, which
    /// ended a word by `op`.
    fn sign(&mut self, c: char, op: Op, slot: usize, out: &mut Vec<Token>) {
        match (op, self.chars[slot].alt.as_deref()) {
            _ if c == '/' => {
                self.end_alt(out);
                self.flush_drawn(out);
            }
            (Op::At('@'), _) => self.draw(b'a', Lone::Sign, out),
            (Op::At('$'), _) => self.draw(b's', Lone::Sign, out),
            (Op::End, Some(&[Op::Push(l)])) if l.is_ascii_alphanumeric() => {
                self.draw(l as u8, Lone::Sign, out);
            }
            _ => {}
        }
    }

    /// Adds `b`, a lowercase letter or a digit, to the row of characters
    /// on their own, which the text has as `lone`.
    fn draw(&mut self, b: u8, lone: Lone, out: &mut Vec<Token>) {
        self.draw_as(b, b, lone, out);
    }

    /// [`Tokenizer::draw`] for one the first reading has as `read`.
    fn draw_as(&mut self, b: u8, read: u8, lone: Lone, out: &mut Vec<Token>) {
        if !extras_on(Extras::Spelled) {
            return;
        }
        if b.is_ascii_digit() && leet(char::from(b)).is_none() {
            return self.flush_drawn(out);
        }
        let d = &mut self.drawn;
        // Longer than a row that's read: it only has to end.
        if d.text.len() > MAX_PLANNED_BYTES {
            return;
        }
        if d.text.is_empty() {
            (d.at, d.letters, d.words, d.other, d.signs) = (self.pos, 0, 0, false, 0);
            d.places.clear();
            d.read.clear();
        }
        d.text.push(char::from(b));
        d.read.push(char::from(read));
        if lone == Lone::Sign && d.places.len() < MAX_PLANNED_BYTES {
            d.signs |= 1 << d.places.len();
        }
        let start = d.at + d.words;
        d.letters +=
            u32::from(matches!(lone, Lone::Letter | Lone::Alike) && b.is_ascii_alphabetic());
        d.words += u32::from(lone != Lone::Sign);
        d.places.push((start, (d.at + d.words).saturating_sub(1)));
        d.other |= lone != Lone::Letter;
        self.work += cost::DRAWN_BYTE;
    }

    /// Ends the row of characters on their own.
    #[inline]
    fn flush_drawn(&mut self, out: &mut Vec<Token>) {
        let d = &self.drawn;
        if (2..=MAX_PLANNED_BYTES).contains(&d.text.len()) && d.letters >= 1 {
            self.end_drawn(out);
        }
        self.drawn.text.clear();
    }

    /// Emits the row's word as extra tokens, in each form a word of its
    /// characters has, and the one that marks a number as an age, if it's
    /// that, from its start to its end. It reads the row with and without
    /// the signs at its ends.
    #[cold]
    fn end_drawn(&mut self, out: &mut Vec<Token>) {
        let d = std::mem::take(&mut self.drawn);
        let n = d.text.len();
        let before = (d.signs.trailing_ones() as usize).min(n);
        let after = ((d.signs << (MAX_PLANNED_BYTES - n)).leading_ones() as usize).min(n - before);
        // How many signs to leave out: none, all but one, all.
        let left_out = |signs: usize| {
            let some = [signs.saturating_sub(1), signs]
                .into_iter()
                .filter(|k| *k > 0);
            std::iter::once(0).chain(some)
        };
        for from in left_out(before) {
            for to in left_out(after) {
                self.row_word(&d, from..n - to, 0, out);
            }
        }
        // And in more ways, unless it spells a number.
        let (from, to) = (before, n - after);
        if extras_on(Extras::All) && d.letters >= 2 && to - from > MIN_SPELLED {
            let (number, work) = d.numbered(from..to);
            self.work += work;
            if !number {
                for (from, to) in [(from + 1, to), (from, to - 1), (from + 1, to - 1)] {
                    if to >= from + MIN_SPELLED {
                        self.row_word(&d, from..to, MIN_TRIMMED_AGE, out);
                    }
                }
            }
        }
        self.drawn = d;
    }

    /// Emits what [`Tokenizer::end_drawn`] does for the characters of `d`
    /// in `range`, with the words that mark an age of `age` characters or
    /// more.
    fn row_word(
        &mut self,
        d: &Drawn,
        range: std::ops::Range<usize>,
        age: usize,
        out: &mut Vec<Token>,
    ) {
        self.work += cost::DRAWN;
        let places = &d.places[range.clone()];
        let spells = places.len() >= MIN_SPELLED
            && d.letters >= 2
            && (d.other || range.len() < d.text.len());
        let mut tokens = std::mem::take(&mut self.row_tokens);
        for text in [&d.text, &d.read]
            .into_iter()
            .take(1 + usize::from(d.read != d.text))
        {
            let text = &text[range.clone()];
            self.work += text.len() as u64 * cost::BYTE;
            tokens.clear();
            for (from, to, hash) in age_words(text).filter(|(from, to, _)| to - from + 1 >= age) {
                let (start, end) = (places[from].0, places[to].1);
                tokens.push((Token::age_word(hash, start, end), true));
            }
            let ages = tokens.len();
            // The first letter's: a form starts there or where the row does.
            let first = text.bytes().take_while(u8::is_ascii_digit).count();
            if spells {
                if text.bytes().any(|b| b.is_ascii_digit()) {
                    let formed = extra_forms(text, u32::MAX, &mut tokens, &mut self.swapped);
                    self.work += u64::from(formed) * cost::FORMED_BYTE;
                }
                // Without the digits around it.
                let word = text.trim_matches(|c: char| c.is_ascii_digit());
                if word.len() >= MIN_SPELLED && word.bytes().all(|b| b.is_ascii_alphabetic()) {
                    let at = u32::from(first > 0);
                    tokens.push((Token::new(at, word).as_extra(), true));
                }
            }
            self.work += tokens.len() as u64 * (cost::PLANNED_TOKEN + cost::TOKEN);
            for (i, (t, _)) in tokens.iter().enumerate() {
                let t = match i < ages {
                    true => *t,
                    // Found above, in its own place.
                    false if crate::core::marks_an_age(t.hash) => continue,
                    false => Token {
                        pos: places[if t.pos == 0 { 0 } else { first }].0,
                        ..*t
                    },
                };
                if self.room(out) {
                    out.push(t);
                } else {
                    self.cut();
                }
            }
        }
        self.row_tokens = tokens;
    }

    #[inline]
    fn flush_spelled(&mut self, out: &mut Vec<Token>) {
        if !self.spelled.is_empty() {
            self.end_spelled(out);
        }
    }

    #[cold]
    fn end_spelled(&mut self, out: &mut Vec<Token>) {
        self.work += cost::SPELLED + self.spelled.len() as u64 * cost::BYTE;
        if self.spelled.chars().count() >= MIN_SPELLED {
            if self.room(out) {
                out.push(Token::new(self.spelled_at, &self.spelled));
            } else {
                self.cut();
            }
        }
        self.spelled.clear();
    }
}

/// [`char::is_alphabetic`], read from a table made once for the
/// characters below U+20000: a word's are looked up several times each,
/// and for some that takes a search.
#[inline]
fn alphabetic(c: char) -> bool {
    static TABLE: std::sync::LazyLock<Box<[u64; 2048]>> = std::sync::LazyLock::new(|| {
        let mut table = Box::new([0; 2048]);
        for c in ('\u{80}'..'\u{20000}').filter(|c| c.is_alphabetic()) {
            table[c as usize / 64] |= 1 << (c as usize % 64);
        }
        table
    });
    match c as usize {
        0..0x80 => c.is_ascii_alphabetic(),
        n @ 0x80..0x20000 => TABLE[n / 64] >> (n % 64) & 1 == 1,
        _ => c.is_alphabetic(),
    }
}

/// Plans `plan.word`'s tokens, positions relative to its first. `most`
/// bounds the bytes its extra forms take ([`extra_forms`]): a word that has
/// some and is longer, or that has more parts than a read keeps, spends the
/// caller's budget, so it's left there. `plain` and `swapped` are scratch
/// space.
fn make_plan(plan: &mut Plan, most: u32, plain: &mut String, swapped: &mut String) {
    plan.tokens.clear();
    plan.formed = 0;
    plan.advance = 0;
    plan.letter = None;
    let raw = &plan.word;
    // `@`, `$` and the letter-for-number digits are ASCII, so bytes
    // find them in any text.
    let special = raw.bytes().any(|b| matches!(b, b'@' | b'$'));
    plain.clear();
    if special {
        plain.extend(raw.split(['@', '$']));
    } else {
        plain.push_str(raw);
    }
    plan.empty = plain.is_empty();
    if plan.empty {
        return;
    }
    let swappable = || {
        let swapped = |b| matches!(b, b'0' | b'1' | b'3' | b'4' | b'5' | b'7' | b'@' | b'$');
        raw.bytes().any(swapped)
            && if raw.is_ascii() {
                raw.bytes().any(|b| b.is_ascii_alphabetic())
            } else {
                raw.chars().any(alphabetic)
            }
    };
    let bounded = most != u32::MAX;
    let mut pos = 0;
    if bounded
        && raw.len() > most as usize
        && extras_on(Extras::Words)
        && !is_hash(plain)
        && swappable()
    {
        plan.formed = most + 1;
        return;
    }
    if is_hash(plain) {
        plan.tokens.push((Token::new(pos, plain), false));
        pos += 1;
    } else {
        // Parts at letter/digit boundaries. A digit is one byte and no
        // other char's bytes look like one, so the boundaries fall on
        // the same byte offsets either way.
        let mut from = 0;
        let mut prev: Option<bool> = None;
        let mut split = 1;
        for (i, b) in plain.bytes().enumerate() {
            let digit = b.is_ascii_digit();
            if prev.is_some_and(|p| p != digit) {
                // Parts past the cap would be cut as they're emitted, so
                // they aren't planned; their positions still count.
                if plan.tokens.len() < MAX_TOKENS {
                    plan.tokens.push((Token::new(pos, &plain[from..i]), true));
                } else if bounded {
                    plan.formed = most + 1;
                    return;
                }
                pos += 1;
                split += 1;
                from = i;
            }
            prev = Some(digit);
        }
        plan.tokens.push((Token::new(pos, &plain[from..]), true));
        pos += 1;
        if split > 1 {
            plan.tokens.push((Token::new(0, plain), true));
        }
        if swappable() {
            swap(raw, swapped, |_, letter| letter);
            if *swapped != *plain && swapped.chars().all(alphabetic) {
                plan.tokens.push((Token::new(0, swapped), true));
            }
            plan.formed = extra_forms(&plan.word, most, &mut plan.tokens, swapped);
            if extras_on(Extras::Spelled) {
                for (from, to, hash) in whole_age_words(&plan.word) {
                    let [start, end] = [from, to].map(|at| part_of(&plan.word, at));
                    if end > start {
                        plan.tokens.push((Token::age_word(hash, start, end), true));
                    }
                }
            }
        }
    }
    plan.advance = pos;
    let mut letters = plain.chars();
    if let (Some(c), None) = (letters.next(), letters.next())
        && alphabetic(c)
    {
        plan.letter = Some(c);
    }
}

/// The words that mark a number as an age ([`crate::core::age_words`]) as
/// `text` spells them, letters or what stands for them, with nothing but
/// digits around: where each starts and ends in `text`, and its hash.
#[inline]
fn age_words(text: &str) -> impl Iterator<Item = (usize, usize, u64)> {
    let text = text.as_bytes();
    // Each has a g or a y, which no digit or sign stands for.
    let any = text.iter().any(|b| matches!(b, b'g' | b'y'));
    let (before, words) = match any {
        true => (
            text.iter().take_while(|b| b.is_ascii_digit()).count(),
            crate::core::age_words(),
        ),
        false => (0, &[][..]),
    };
    let reads = |(&b, l): (&u8, u8)| b == l || leet(char::from(b)) == Some(char::from(l));
    // It starts at the first letter, or at a digit that stands for one just
    // before.
    let starts = before.saturating_sub(1)..=before;
    starts.flat_map(move |from| {
        words.iter().filter_map(move |(word, hash)| {
            let at = text.get(from..from + word.len())?;
            let after = &text[from + word.len()..];
            let found =
                at.iter().zip(word.bytes()).all(reads) && after.iter().all(|b| b.is_ascii_digit());
            found.then_some((from, from + word.len() - 1, *hash))
        })
    })
}

/// [`age_words`] of a word: one that ends within a number isn't, as the
/// rest of it stands between the word and what follows. Signs after it are
/// no part of it.
fn whole_age_words(word: &str) -> impl Iterator<Item = (usize, usize, u64)> {
    let word = word.trim_end_matches(['@', '$']);
    let digit = |at: usize| word.as_bytes().get(at).is_some_and(u8::is_ascii_digit);
    age_words(word).filter(move |&(_, to, _)| !(digit(to) && digit(to + 1)))
}

/// The part of a word the byte at `at` is in, as `make_plan` splits them.
fn part_of(word: &str, at: usize) -> u32 {
    let (mut part, mut digit) = (0, None);
    for c in word[..=at].chars().filter(|c| !matches!(c, '@' | '$')) {
        let d = c.is_ascii_digit();
        part += u32::from(digit.is_some_and(|p| p != d));
        digit = Some(d);
    }
    part
}

/// Whether `b`, a letter or digit of ASCII, is a letter or stands for one:
/// any other ends a row of characters on their own.
#[inline]
fn stands_for_a_letter(b: u8) -> bool {
    !b.is_ascii_digit() || leet(char::from(b)).is_some()
}

/// Whether the character on its own at `text[i]` has a longer word on both
/// sides, a character away: no row of them, as [`short_row`] would find.
#[inline]
fn between_words(text: &[u8], i: usize) -> bool {
    let word = |b: u8| WORD[usize::from(b)];
    match (
        i.checked_sub(2).and_then(|k| text.get(k..i)),
        text.get(i + 1..i + 4),
    ) {
        // The word before may end in a sign, never the character between.
        (Some(&[a, b]), Some(&[c, d, e])) => {
            word(a) == START && word(b) == 0 && word(c) == 0 && word(d) == START && word(e) != 0
        }
        _ => false,
    }
}

/// Where the characters on their own from `text[i]` on end, one, if they
/// are too few for a word whatever they are ([`Tokenizer::row`]): the most
/// common case, so it's found first. And how many bytes it read.
#[inline(never)]
fn short_row(text: &[u8], i: usize) -> (Option<usize>, usize) {
    let mut from = i;
    while from > 0 && WORD[usize::from(text[from - 1])] != START {
        from -= 1;
        // A sign before it: rare, and read whole.
        if matches!(text[from], b'@' | b'$') {
            return (None, i - from);
        }
    }
    let (mut at, mut more) = (i + 1, 0);
    while let Some(&b) = text.get(at) {
        match WORD[usize::from(b)] {
            START
                if stands_for_a_letter(b)
                    && text.get(at + 1).is_none_or(|b| WORD[usize::from(*b)] == 0) =>
            {
                more += 1;
            }
            START => break,
            0 if b == b'/' => break,
            0 => {}
            // A sign.
            _ => more += 1,
        }
        if more + 1 >= MIN_SPELLED {
            return (None, at - from);
        }
        at += 1;
    }
    // The one word of two characters that's read from a row.
    if more == 1 && matches!(text[i], b'y' | b'Y') {
        return (None, at - from);
    }
    (Some(at), at - from)
}

/// Whether a run is the start of a season and episode (`s01e0`): its
/// letters are only an s first and an e after digits.
fn is_episode(run: &str) -> bool {
    run.strip_prefix('s').is_some_and(|r| {
        let rest = r.trim_start_matches(|c: char| c.is_ascii_digit());
        rest.len() < r.len()
            && rest
                .strip_prefix('e')
                .is_some_and(|e| e.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Whether a row spells a number: a season, episode, date, version or
/// resolution, or the word beside one. Its letters are words that stand
/// beside a number ([`beside`]), or a single one where a number has it
/// ([`SHAPES`]).
fn numbered(row: &[u8]) -> bool {
    let mut shape = [0; 6];
    let mut n = 0;
    let mut rest = row;
    while !rest.is_empty() {
        let run = rest.iter().take_while(|b| !b.is_ascii_digit()).count();
        let letters = &rest[..run];
        let digits = rest[run..].iter().take_while(|b| b.is_ascii_digit());
        rest = &rest[run + digits.count()..];
        let letter = match letters {
            _ if all_beside(letters) => None,
            [b] => Some(*b),
            _ => return false,
        };
        // The last run may have no digits after it.
        let digit =
            (!rest.is_empty() || row.last().is_some_and(u8::is_ascii_digit)).then_some(b'0');
        for b in letter.into_iter().chain(digit) {
            if b == b'0' && n > 0 && shape[n - 1] == b'0' {
                continue;
            }
            if n == shape.len() {
                return false;
            }
            shape[n] = b;
            n += 1;
        }
    }
    let shape = &shape[..n];
    !row.is_empty() && (n == 0 || SHAPES.iter().any(|s| s.as_bytes() == shape))
}

/// The shapes of a number that has single letters: a 0 for each run of its
/// digits, and no word that stands beside a number.
const SHAPES: [&str; 23] = [
    "0", "s0", "e0", "s0e", "0e", "0e0", "s0e0", "s0e0e", "s0e0e0", "s0e0p", "s0e0i", "v0", "v0a",
    "v0b", "v0a0", "v0b0", "v0r0", "0p", "0i", "0k", "0x0", "0x0p", "0x0i",
];

/// Whether `letters` are words that stand beside a number, one after the
/// other: each place is looked at once, however many ways lead there.
fn all_beside(letters: &[u8]) -> bool {
    // A bit for each place a word ends at, or the first starts at.
    let mut ends = 1u128;
    debug_assert!(letters.len() <= MAX_PLANNED_BYTES);
    for at in 0..letters.len() {
        if ends >> at == 0 {
            return false;
        }
        if ends >> at & 1 == 1 {
            let words = beside(letters[at]).iter();
            for w in words.filter(|w| letters[at..].starts_with(w.as_bytes())) {
                ends |= 1 << (at + w.len());
            }
        }
    }
    ends >> letters.len() & 1 == 1
}

/// The words that stand beside a number and start with `first`.
fn beside(first: u8) -> &'static [&'static str] {
    match first {
        b'a' => &["alpha", "am", "apr", "april", "aug", "august"],
        b'b' => &["beta", "bit", "build"],
        b'c' => &["cd", "ch", "chapter"],
        b'd' => &["dec", "december", "disc", "disk", "dvd"],
        b'e' => &["ep", "episode", "eps"],
        b'f' => &["feb", "february", "fps", "fri"],
        b'h' => &["hd"],
        b'j' => &["jan", "january", "jul", "july", "jun", "june"],
        b'm' => &["mar", "march", "may", "mon"],
        b'n' => &["nd", "no", "nov", "november"],
        b'o' => &["oct", "october"],
        b'p' => &["part", "pm", "pt"],
        b'r' => &["rc", "rd", "rev"],
        b's' => &["season", "sep", "sept", "september", "st", "sun"],
        b't' => &["th"],
        b'v' => &["ver", "version", "vol", "volume"],
        b'w' => &["wed"],
        _ => &[],
    }
}

#[cfg(test)]
thread_local! {
    /// The extra tokens this thread's tokenizers make, and charge for
    /// (`core::newly_held_tests`). Set before the thread reads anything.
    pub(crate) static EXTRAS: std::cell::Cell<Extras> = const { std::cell::Cell::new(Extras::All) };
}

/// Which extra tokens are made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Extras {
    #[cfg(test)]
    None,
    /// A word's own.
    Words,
    /// Spelled-out words' too, and where a word ends.
    Spelled,
    /// What X-filter19-fix-c adds.
    All,
}

/// Whether extra tokens of `kind` are made: always, but for a test's
/// comparison.
#[inline]
fn extras_on(kind: Extras) -> bool {
    #[cfg(test)]
    let on = EXTRAS.get() >= kind;
    #[cfg(not(test))]
    let on = kind <= Extras::All;
    on
}

/// The most extra forms a word gets.
pub(crate) const MAX_FORMS: usize = 8;

/// More readings of a word that holds letters and swapped digits, each an
/// extra token: a 1 as an l too, and the letters of a word that holds
/// other digits as well. Each run of letters and swapped digits is read
/// whole, and without the digits on either side. Returns the bytes they
/// took. One that would take them past `most` isn't made, and counts: the
/// caller's budget is spent.
fn extra_forms(raw: &str, most: u32, tokens: &mut Vec<(Token, bool)>, form: &mut String) -> u32 {
    if !extras_on(Extras::Words) {
        return 0;
    }
    let from = tokens.len();
    let mut formed: u32 = 0;
    // The part the character is in, as `make_plan` splits them.
    let (mut part, mut digit) = (0, None);
    // The run's start and part, and its letters' first (with its part) and
    // end.
    let mut run: Option<(usize, u32)> = None;
    let mut letters: Option<(usize, u32, usize)> = None;
    let mut count = 0;
    let mut after = 0;
    loop {
        let at = after;
        let next = raw[at..].chars().next();
        if let Some(c) = next {
            after += c.len_utf8();
            if !matches!(c, '@' | '$') {
                let d = c.is_ascii_digit();
                part += u32::from(digit.is_some_and(|p| p != d));
                digit = Some(d);
            }
            if alphabetic(c) {
                count += 1;
                // The letters after it are of the same part.
                if c.is_ascii() {
                    let more = &raw.as_bytes()[after..];
                    let more = more.iter().take_while(|b| b.is_ascii_alphabetic());
                    let more = more.count();
                    (after, count) = (after + more, count + more);
                }
                run.get_or_insert((at, part));
                letters.get_or_insert((at, part, at)).2 = after;
                continue;
            }
            if leet(c).is_some() {
                run.get_or_insert((at, part));
                continue;
            }
        }
        let n = std::mem::take(&mut count);
        if let (Some((start, p)), Some((first, q, last))) = (run.take(), letters.take())
            && (n > 1 || (at - start == raw.len() && raw.len() > 3))
            && !is_episode(&raw[start..at])
        {
            let (before, after) = (first != start, last != at);
            for (pos, text) in [
                Some((p, &raw[start..at])),
                (before || after).then_some((q, &raw[first..last])),
                (before && after).then_some((p, &raw[start..last])),
                (before && after).then_some((q, &raw[first..at])),
            ]
            .into_iter()
            .flatten()
            {
                if !text.bytes().any(|b| leet(char::from(b)).is_some()) {
                    continue;
                }
                let ones = text.bytes().filter(|b| *b == b'1').count();
                let ways: u32 = if ones <= 2 { 1 << ones } else { 2 };
                for way in 0..ways {
                    if tokens.len() - from >= MAX_FORMS {
                        return formed;
                    }
                    formed = formed.saturating_add(text.len() as u32);
                    if formed > most {
                        return formed;
                    }
                    let mut nth = 0;
                    swap(text, form, |c, letter| {
                        if c != '1' {
                            return letter;
                        }
                        let l = if ones <= 2 { way >> nth & 1 } else { way };
                        nth += 1;
                        if l == 1 { 'l' } else { 'i' }
                    });
                    let t = Token::new(pos, form).as_extra();
                    // Beside the forms so far, only the word's whole and
                    // swapped ones, the last two before, can be the same.
                    let near = &tokens[from.saturating_sub(2)..];
                    if !near.iter().any(|(o, _)| (o.pos, o.hash) == (pos, t.hash)) {
                        tokens.push((t, true));
                    }
                }
            }
        }
        if next.is_none() {
            return formed;
        }
    }
}

/// Whether `text` has a word of over 32 bytes holding a digit, `@`, `$`
/// or a character that isn't ASCII, other than a hex info hash: such
/// torrents are judged first in a re-judge (`core::rejudge_first`). A word
/// here runs between the ASCII bytes that always end one, so it may be
/// longer than the tokenizer's. For ordering, never for judging.
pub(crate) fn long_mixed(text: &str) -> bool {
    text.as_bytes()
        .split(|&b| WORD[usize::from(b)] == 0 && b.is_ascii())
        .any(|w| {
            w.len() > 32
                && w.iter()
                    .any(|b| b.is_ascii_digit() || matches!(b, b'@' | b'$') || !b.is_ascii())
                && !(matches!(w.len(), 40 | 64) && w.iter().all(u8::is_ascii_hexdigit))
        })
}

/// Whether a word is an info hash in hex (v1 or v2): read whole, not
/// split or re-read. Every other word, however long, is.
fn is_hash(word: &str) -> bool {
    matches!(word.len(), 40 | 64) && word.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A word's slot in the plan cache: cheap, since a hit compares the
/// whole word.
fn slot(word: &str) -> usize {
    let b = word.as_bytes();
    let n = b.len();
    let at = |i: usize| u64::from(b[i]);
    let mix = (n as u64)
        ^ (at(0) << 8)
        ^ (at(n / 2) << 16)
        ^ (at(n - 1) << 24)
        ^ (at(n.saturating_sub(2)) << 32);
    (crate::hash::fmix64(mix) as usize) % PLANS
}

/// Places in [`Tokenizer::kept`]: a power of two.
const KEPT: usize = 2048;

/// A word's two places in [`Tokenizer::kept`], from all its bytes, so
/// words that share a [`slot`] seldom share these too. A word is kept in
/// whichever is free, so the table fills well before words overflow to
/// [`Tokenizer::plan_spill`].
fn places(word: &str) -> [usize; 2] {
    let h = word.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    let h = crate::hash::fmix64(h);
    [h as usize % KEPT, (h >> 32) as usize % KEPT]
}

/// Runs `f` with this thread's tokenizer, or a new one if it's in use.
///
/// One tokenizer is kept per thread, for the core and keyword entries
/// alike: a new one sets up its word plans on its first word and frees
/// them after, which cost more than the words did, and the two read the
/// same words (§20.8). A tokenizer's tokens never depend on what it read
/// before (`same_tokens_when_reused`).
pub(crate) fn with_tokenizer<R>(f: impl FnOnce(&mut Tokenizer) -> R) -> R {
    thread_local! {
        static TOKENIZER: std::cell::RefCell<Tokenizer> = Default::default();
    }
    let mut f = Some(f);
    let reused = TOKENIZER.try_with(|t| {
        t.try_borrow_mut()
            .ok()
            .map(|mut t| (f.take().expect("called once"))(&mut t))
    });
    match reused {
        Ok(Some(r)) => r,
        // A call inside `f` (the thread's tokenizer is borrowed) or during
        // thread teardown gets a new tokenizer, silently: the same tokens,
        // only without the cached plans, so a nested call is slow, never
        // wrong. Callers keep their calls apart (`Doc::normalized` reads the
        // name and then the paths, one call each).
        _ => (f.take().expect("not called"))(&mut Tokenizer::default()),
    }
}

/// Runs `f` with this thread's tokenizer for the earlier reading
/// ([`Tokenizer::splitting`]), or a new one if it's in use, as
/// [`with_tokenizer`] does for the main one. Kept per thread, so a read
/// that trades through [`Tokenizer::kept`] doesn't allocate and free the
/// table each time. Its meter is stopped when `f` returns, a panic
/// included, so a meter `f` starts never reaches the next caller.
pub(crate) fn with_splitting<R>(f: impl FnOnce(&mut Tokenizer) -> R) -> R {
    thread_local! {
        static SPLITTING: std::cell::RefCell<Tokenizer> =
            std::cell::RefCell::new(Tokenizer::splitting());
    }
    let mut f = Some(f);
    let reused = SPLITTING.try_with(|t| {
        t.try_borrow_mut().ok().map(|mut t| {
            let tok = Unmeter(&mut t);
            (f.take().expect("called once"))(&mut *tok.0)
        })
    });
    match reused {
        Ok(Some(r)) => r,
        _ => (f.take().expect("not called"))(&mut Tokenizer::splitting()),
    }
}

/// Lets go of what this thread's tokenizers hold of the texts they read,
/// and the core's buffers ([`memory::within`]).
pub(crate) fn release() {
    with_tokenizer(Tokenizer::release);
    with_splitting(Tokenizer::release);
    crate::core::release();
}

/// Starts this thread's tokenizers and the core's buffers anew
/// ([`memory::start_over`]).
pub(crate) fn start_over() {
    with_tokenizer(|t| *t = Tokenizer::default());
    with_splitting(|t| *t = Tokenizer::splitting());
    crate::core::release();
}

/// Appends the tokens of `text` to `out`, positions starting at 0.
/// Without the extra ones ([`Kind`]).
pub fn tokens(text: &str, out: &mut Vec<Token>) {
    let from = out.len();
    with_tokenizer(|t| t.text(text, out));
    let mut kept = from;
    for i in from..out.len() {
        if !out[i].extra() {
            out[kept] = out[i];
            kept += 1;
        }
    }
    out.truncate(kept);
}

/// Appends every token of `text` to `out`, the extra ones too, positions
/// starting at 0.
pub(crate) fn all_tokens(text: &str, out: &mut Vec<Token>) {
    with_tokenizer(|t| t.text(text, out));
}

/// Whether a word of `texts` is read in other ways too, as extra tokens
/// ([`Kind`]).
pub fn reads_other_ways<'a>(texts: impl IntoIterator<Item = &'a str>) -> bool {
    let mut out = Vec::new();
    texts.into_iter().any(|text| {
        out.clear();
        with_tokenizer(|t| t.text(text, &mut out));
        out.iter().any(Token::extra)
    })
}

/// A text read up to just after a `/`, so texts that start with it go
/// on from there ([`Tokenizer::resume`]).
#[derive(Debug, Default)]
struct Paused {
    tokens: Vec<Token>,
    pos: u32,
    spelled: String,
    spelled_at: u32,
    /// No spelled-out run was open at any of its `/`s, so a path in the
    /// folder gets the same tokens with its segments read apart
    /// ([`Tokenizer::path`]), as the core reads them.
    apart: bool,
    /// The meter's work for reading the folder, charged again for each
    /// path that the core reads a second time with its segments apart.
    cost: u64,
    /// What it asked for ([`memory::take`]).
    asked: usize,
}

/// The most tokens a text of `bytes` gives: with everything a word can
/// read as, far fewer than this for each of its bytes.
pub(crate) const fn most_tokens(bytes: usize) -> usize {
    64 + 8 * bytes
}

impl Paused {
    /// Asks for what a folder of `bytes` can take here, on top of what an
    /// earlier one did.
    fn room(&mut self, bytes: usize) -> bool {
        // Twice: it doubles as it grows.
        let most = 2 * most_tokens(bytes) * size_of::<Token>();
        let granted = most <= self.asked || memory::take(most - self.asked);
        if granted {
            self.asked = self.asked.max(most);
        }
        granted
    }
}

impl Tokenizer {
    /// Lets go of what grew with the texts read, so that nothing of one
    /// torrent is held while the next is read ([`memory::within`]).
    fn release(&mut self) {
        self.folders = Default::default();
        self.plan_spill = Default::default();
        self.char_spill = Default::default();
        self.kept_words = 0;
    }

    /// Reads `dirs` joined by `/` with a `/` after, the start of a text,
    /// into `into`. It ends with a `/`, where no word goes on, so the
    /// state between words is all there is to keep: the position and a
    /// spelled-out run, which goes on over a `/` in one text. A `/` only
    /// ends a word, as the end of a feed does, so each folder is fed on
    /// its own, and whether a run is open at each `/` noted.
    fn pause(&mut self, dirs: &[String], into: &mut Paused) {
        into.tokens.clear();
        let (before, cold) = (self.work, self.cold);
        self.begin(0, 0);
        into.apart = true;
        for d in dirs {
            self.feed(d, &mut into.tokens);
            into.apart &= self.spelled.is_empty();
        }
        let bytes: usize = dirs.iter().map(String::len).sum();
        // What this read cost, and its caches again as if cold: the core's
        // second read may miss them.
        into.cost = (self.work - before + (self.cold - cold)).max(bytes as u64 * cost::BYTE);
        into.pos = self.pos;
        into.spelled.clear();
        into.spelled.push_str(&self.spelled);
        into.spelled_at = self.spelled_at;
    }

    /// Appends the tokens of the text `paused`'s prefix and then `rest`,
    /// as [`Tokenizer::text`] gives them for the two joined. Compatibility
    /// decomposition reads the two alike: it reorders only runs of
    /// combining marks, and a `/` ends any run.
    fn resume(&mut self, paused: &Paused, rest: &str, out: &mut Vec<Token>) {
        let start = out.len();
        out.extend_from_slice(&paused.tokens);
        self.charge(paused.tokens.len());
        self.begin(start, paused.pos);
        self.spelled.push_str(&paused.spelled);
        self.spelled_at = paused.spelled_at;
        self.segment(rest, out);
    }
}

/// Folders [`paths`] remembers: a season's episodes and subtitles
/// alternate between two.
const FOLDERS: usize = 4;

/// Appends every token of each path, its segments joined by `/`, the
/// extra ones too, which [`tokens`] leaves out, and the end of each in
/// `out` to `ends`. Paths in one folder read its part once.
pub fn paths<'p>(
    paths: impl IntoIterator<Item = &'p [String]>,
    out: &mut Vec<Token>,
    ends: &mut Vec<usize>,
) {
    paths_apart(paths, &mut Flat { out, ends }, &mut Vec::new());
}

/// Where the tokens of a torrent's texts go, one text after another.
pub(crate) trait Sink {
    /// The buffer the next text is appended to, with room for `tokens`
    /// more, or `None` where there's none to be had ([`memory::take`]).
    fn begin(&mut self, tokens: usize) -> Option<&mut Vec<Token>>;
    /// The text begun last is whole; without one, the next is empty. False
    /// without the room to note it.
    fn end(&mut self) -> bool;
    /// The tokens of every text so far.
    fn total(&self) -> usize;
}

/// Every text in one buffer, and where each ends in it.
pub(crate) struct Flat<'a> {
    pub(crate) out: &'a mut Vec<Token>,
    pub(crate) ends: &'a mut Vec<usize>,
}

impl Sink for Flat<'_> {
    fn begin(&mut self, _: usize) -> Option<&mut Vec<Token>> {
        Some(self.out)
    }

    fn end(&mut self) -> bool {
        self.ends.push(self.out.len());
        true
    }

    fn total(&self) -> usize {
        self.out.len()
    }
}

/// Tokens a block of [`Blocks`] has room for: 1 MiB of them.
const BLOCK: usize = 1 << 16;

/// Texts in tokens, each whole in one of several blocks. A list this long
/// never moves as it grows: a full block stays where it is, and the next
/// text starts another.
#[derive(Debug, Default)]
pub(crate) struct Blocks {
    /// The blocks before the last one.
    full: Vec<Vec<Token>>,
    last: Vec<Token>,
    /// Each text's block, and where it ends there.
    ends: Vec<(u32, u32)>,
    /// The tokens of the blocks before the last one.
    before: usize,
}

impl Blocks {
    /// Room for `tokens` in `texts` texts to begin with.
    pub(crate) fn sized(tokens: usize, texts: usize) -> Blocks {
        let mut blocks = Blocks::default();
        if memory::take(tokens * size_of::<Token>() + texts * size_of::<(u32, u32)>()) {
            blocks.last.reserve_exact(tokens);
            blocks.ends.reserve_exact(texts);
        }
        blocks
    }

    /// Empties it, keeping its last block, the largest: the next torrent
    /// like this one fits in it.
    pub(crate) fn clear(&mut self) {
        self.full.clear();
        self.last.clear();
        self.ends.clear();
        self.before = 0;
    }

    /// Whether it has room for more than `most` tokens or texts.
    pub(crate) fn holds_over(&self, most: usize) -> bool {
        self.room() > most || self.ends.capacity() > most
    }

    /// The tokens it has room for.
    fn room(&self) -> usize {
        self.full.iter().map(Vec::capacity).sum::<usize>() + self.last.capacity()
    }

    /// How many texts it has.
    pub(crate) fn len(&self) -> usize {
        self.ends.len()
    }

    /// Text `i`'s tokens.
    pub(crate) fn text(&self, i: usize) -> &[Token] {
        let (block, end) = self.ends[i];
        let start = match i.checked_sub(1).map(|p| self.ends[p]) {
            Some((b, end)) if b == block => end,
            Some(_) | None => 0,
        };
        let tokens = self.full.get(block as usize).unwrap_or(&self.last);
        &tokens[start as usize..end as usize]
    }

    /// Every text's tokens, in order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &[Token]> {
        (0..self.len()).map(|i| self.text(i))
    }

    /// Starts another block, with room for `tokens` at least. False without
    /// the memory for it.
    #[cold]
    fn another(&mut self, tokens: usize) -> bool {
        // Twice the one before, up to a whole block.
        let next = (2 * self.last.capacity()).clamp(256, BLOCK).max(tokens);
        if !memory::take(next * size_of::<Token>()) {
            return false;
        }
        let full = std::mem::replace(&mut self.last, Vec::with_capacity(next));
        self.before += full.len();
        // One nothing was read into has no text in it.
        if !full.is_empty()
            || self
                .ends
                .last()
                .is_some_and(|e| e.0 as usize == self.full.len())
        {
            self.full.push(full);
        }
        true
    }

    /// The bytes it holds.
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.room() * size_of::<Token>() + self.ends.capacity() * size_of::<(u32, u32)>()
    }
}

impl Sink for Blocks {
    #[inline]
    fn begin(&mut self, tokens: usize) -> Option<&mut Vec<Token>> {
        let room = self.last.capacity() - self.last.len();
        if room < tokens && !self.another(tokens) {
            return None;
        }
        Some(&mut self.last)
    }

    #[inline]
    fn end(&mut self) -> bool {
        let room = memory::room_for_one(&mut self.ends);
        if room {
            self.ends
                .push((self.full.len() as u32, self.last.len() as u32));
        }
        room
    }

    #[inline]
    fn total(&self) -> usize {
        self.before + self.last.len()
    }
}

/// A torrent's name and paths in tokens, read once for keyword entries
/// ([`paths_apart`]), for the core to reuse where it would read the same.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Read<'a> {
    /// The name's, then each path's.
    pub(crate) texts: &'a Blocks,
    /// Whether each path reads the same with its segments apart.
    pub(crate) apart: &'a [bool],
    /// The read passed the core's work budget ([`read_whole`]): its
    /// tokens stop short.
    pub(crate) over: bool,
    /// The work the read took ([`Metered::work`]), zero where it's over.
    pub(crate) work: u64,
    /// A text holds a [`mark`] ([`Metered::marks`]).
    pub(crate) marks: bool,
}

impl<'a> Read<'a> {
    /// The name's tokens, as [`Tokenizer::text`] gives them.
    pub(crate) fn name(self) -> &'a [Token] {
        self.texts.text(0)
    }

    /// Path `i`'s tokens, if they're what [`Tokenizer::path`] gives for
    /// its segments.
    pub(crate) fn path(self, i: usize) -> Option<&'a [Token]> {
        (self.apart.get(i) == Some(&true)).then(|| self.texts.text(i + 1))
    }
}

/// [`paths`], and for each path whether its segments read apart
/// ([`Tokenizer::path`]) give the same tokens: unless a spelled-out run
/// is open at one of its `/`s, which goes on over it in one text and
/// ends at it read apart.
pub(crate) fn paths_apart<'p>(
    paths: impl IntoIterator<Item = &'p [String]>,
    out: &mut impl Sink,
    apart: &mut Vec<bool>,
) {
    with_tokenizer(|tok| paths_apart_with(tok, paths, out, apart));
}

/// What a metered read of a torrent found ([`read_whole`], [`read_split`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Metered {
    /// The work it took, or `None` once that passed the core's budget.
    pub(crate) work: Option<u64>,
    /// A text held a [`mark`], so it reads differently in the earlier
    /// reading ([`splits`], without reading the text again).
    pub(crate) marks: bool,
}

/// Stops metering `tok` when dropped, so a panic mid-read never leaves
/// the thread's tokenizer metered (and every later read of it empty).
struct Unmeter<'t>(&'t mut Tokenizer);

impl Drop for Unmeter<'_> {
    fn drop(&mut self) {
        self.0.meter(0);
    }
}

/// A torrent's name and every path read as [`paths_apart`] reads them,
/// metered against the core's work budget ([`crate::core::BUDGET`]),
/// the rest read as nothing once past it (an empty text for each path
/// left, so the ends still line up with the files).
pub(crate) fn read_whole<'p>(
    name: &str,
    paths: impl IntoIterator<Item = &'p [String]>,
    out: &mut impl Sink,
    apart: &mut Vec<bool>,
) -> Metered {
    with_tokenizer(|tok| read_with(tok, name, paths, out, apart))
}

/// [`read_whole`] in the earlier reading ([`Tokenizer::splitting`]), with
/// the thread's tokenizer for it ([`with_splitting`]), metered against the
/// same budget. Paths read alike either way here: in one folder they share
/// its part.
pub(crate) fn read_split<'p>(
    name: &str,
    paths: impl IntoIterator<Item = &'p [String]>,
    out: &mut impl Sink,
) -> Metered {
    with_splitting(|tok| read_with(tok, name, paths, out, &mut Vec::new()))
}

fn read_with<'p>(
    tok: &mut Tokenizer,
    name: &str,
    paths: impl IntoIterator<Item = &'p [String]>,
    out: &mut impl Sink,
    apart: &mut Vec<bool>,
) -> Metered {
    tok.meter(crate::core::budget());
    let tok = Unmeter(tok);
    // Paths are read in turn, so the whole read is cut at the cap too.
    match out.begin(most_tokens(name.len())) {
        Some(text) => tok.0.text(name, text),
        None => tok.0.cut(),
    }
    if !out.end() {
        tok.0.cut();
    }
    paths_apart_with(tok.0, paths, out, apart);
    Metered {
        work: (!tok.0.over()).then_some(tok.0.work),
        marks: tok.0.saw_mark,
    }
}

fn paths_apart_with<'p>(
    tok: &mut Tokenizer,
    paths: impl IntoIterator<Item = &'p [String]>,
    out: &mut impl Sink,
    apart: &mut Vec<bool>,
) {
    let mut paused = std::mem::take(&mut tok.folders);
    let mut dirs_of: [&[String]; FOLDERS] = [&[]; FOLDERS];
    let (mut known, mut next) = (0, 0);
    for path in paths {
        if out.total() >= MAX_TOKENS || !memory::room_for_one(apart) {
            tok.cut();
        }
        if tok.over() {
            // Being stopped cuts it, so it's only asked here.
            if memory::stopped() || !out.end() {
                break;
            }
            apart.push(true);
            continue;
        }
        let bytes: usize = path.iter().map(String::len).sum();
        tok.work += cost::FILE + path.len() as u64 * cost::SEGMENT + bytes as u64 / cost::COMPARED;
        match path.split_last() {
            Some((name, dirs)) if !dirs.is_empty() => {
                let slot = match dirs_of[..known].iter().position(|d| *d == dirs) {
                    Some(slot) => slot,
                    None => {
                        let slot = if known < FOLDERS {
                            known += 1;
                            known - 1
                        } else {
                            let slot = next;
                            next = (next + 1) % FOLDERS;
                            slot
                        };
                        if !paused[slot].room(bytes - name.len()) {
                            tok.cut();
                            break;
                        }
                        dirs_of[slot] = dirs;
                        tok.pause(dirs, &mut paused[slot]);
                        slot
                    }
                };
                let paused = &paused[slot];
                let Some(text) = out.begin(paused.tokens.len() + most_tokens(name.len())) else {
                    tok.cut();
                    break;
                };
                let (before, cold, start) = (tok.work, tok.cold, text.len());
                tok.resume(paused, name, text);
                if !paused.apart {
                    // The core reads this path again with its segments
                    // apart (`Read::path`), so the meter counts that
                    // read too: its folder in full, its name as this
                    // read of it cost and its caches again as if cold
                    // (the second read may miss them), its least, and
                    // its tokens looked at. A read that can't fit the
                    // text's cap is past the budget.
                    let again = text.len() - start;
                    if again + path.len() >= MAX_TOKENS {
                        tok.cut();
                    }
                    tok.work += paused.cost
                        + (tok.work - before)
                        + (tok.cold - cold)
                        + least_path_cost(path)
                        + again as u64 * cost::TOKEN;
                }
                apart.push(paused.apart);
            }
            // One segment is its own text; none is an empty one.
            Some((name, _)) => {
                let Some(text) = out.begin(most_tokens(name.len())) else {
                    tok.cut();
                    break;
                };
                tok.text(name, text);
                apart.push(true);
            }
            None => apart.push(true),
        }
        if !out.end() {
            tok.cut();
            break;
        }
    }
    // Wherever it was stopped, what it read isn't the whole torrent.
    if memory::stopped() {
        tok.cut();
    }
    tok.folders = paused;
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use proptest::prelude::{Strategy, prop_oneof};

    /// A metered read of `name` and `paths`: its work, its cold work and
    /// its tokens, the tokenizer left unmetered after.
    fn metered(tok: &mut Tokenizer, name: &str, paths: &[Vec<String>]) -> (u64, u64, Vec<Token>) {
        let (mut out, mut ends, mut apart) = (Vec::new(), Vec::new(), Vec::new());
        tok.meter(crate::core::BUDGET);
        tok.text(name, &mut out);
        ends.push(out.len());
        paths_apart_with(
            tok,
            paths.iter().map(|p| &p[..]),
            &mut Flat {
                out: &mut out,
                ends: &mut ends,
            },
            &mut apart,
        );
        let read = (tok.work, tok.cold, out);
        tok.meter(0);
        read
    }

    /// Random text from a small vocabulary, so its words and characters
    /// keep meeting in the tokenizer's caches: a name and some paths.
    fn colliding(seed: u64) -> (String, Vec<Vec<String>>) {
        let mut x = seed | 1;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let table = confusables::LOOKS.iter().step_by(400).map(|e| e.0);
        let letters: Vec<char> = "abcdefghij0123"
            .chars()
            // Some of the table's, and what shares their slots.
            .chain(table.clone())
            .chain(table.filter_map(|c| char::from_u32(c as u32 + CHARS as u32)))
            .chain((0..6).filter_map(|k| char::from_u32(0x4E00 + k * 2048)))
            .collect();
        let size = 200 + (next() % 3_000) as usize;
        let vocabulary: Vec<String> = (0..size)
            .map(|_| {
                let len = 1 + next() % 6;
                (0..len)
                    .map(|_| letters[next() as usize % letters.len()])
                    .collect()
            })
            .collect();
        let mut words = |n: usize| {
            let mut s = String::new();
            for _ in 0..n {
                s.push_str(&vocabulary[next() as usize % vocabulary.len()]);
                s.push(' ');
            }
            s
        };
        let name = words(400);
        let folders: Vec<String> = (0..3).map(|_| words(4)).collect();
        let paths = (0..40)
            .map(|i| vec![folders[i % 3].clone(), words(30)])
            .collect();
        (name, paths)
    }

    /// What a panic left half written in this thread's word plans isn't
    /// read again once the thread starts over.
    #[test]
    fn a_thread_starts_over_after_a_panic() {
        let read = || {
            let mut out = Vec::new();
            tokens("Quiet.River.Documentary.2021", &mut out);
            let mut whole = Vec::new();
            with_splitting(|t| t.text("Quiet.River.Documentary.2021", &mut whole));
            (out, whole)
        };
        let spoil = |t: &mut Tokenizer| t.plans.iter_mut().for_each(|p| p.tokens.clear());
        let clean = read();
        with_tokenizer(spoil);
        with_splitting(spoil);
        let spoilt = read();
        assert!(spoilt.0 != clean.0 && spoilt.1 != clean.1, "plans are kept");
        crate::memory::start_over();
        assert_eq!(read(), clean);
    }

    /// A read costs the same, and reads the same, on a tokenizer that
    /// earlier reads left in any state as on a new one: its caches and
    /// what it keeps between reads change how fast it reads, never what a
    /// read is charged. Both readings' tokenizers, the joined one and the
    /// earlier one ([`Tokenizer::splitting`], kept per thread by
    /// [`with_splitting`]), on texts with marks and without
    /// (X-filter-split-nits).
    #[test]
    fn a_read_costs_the_same_whatever_came_before() {
        // A mark after every `a`: the earlier reading ends a word there,
        // the joined one reads on and pays for it.
        let mark = |s: &str| s.replace('a', "a\u{0600}");
        let new = |earlier: bool| {
            if earlier {
                Tokenizer::splitting()
            } else {
                Tokenizer::default()
            }
        };
        let mut apart = 0;
        for (reading, earlier) in [("joined", false), ("earlier", true)] {
            for marks in [false, true] {
                let text = |seed: u64| {
                    let (name, paths) = colliding(seed);
                    if !marks {
                        return (name, paths);
                    }
                    let paths = paths
                        .iter()
                        .map(|p| p.iter().map(|s| mark(s)).collect())
                        .collect();
                    (mark(&name), paths)
                };
                for case in 0..48u64 {
                    let (name, paths) = text(case * 7 + 1);
                    let fresh = metered(&mut new(earlier), &name, &paths);
                    if marks && earlier {
                        let joined = metered(&mut Tokenizer::default(), &name, &paths);
                        apart += usize::from(joined.2 != fresh.2);
                    }
                    let mut used = new(earlier);
                    for earlier in 0..(1 + case % 4) {
                        let (n, p) = text(case * 131 + earlier * 17 + 3);
                        metered(&mut used, &n, &p);
                        // An unmetered read between them, too.
                        let mut out = Vec::new();
                        used.text(&n, &mut out);
                    }
                    let at = format!("{reading} reading, marks {marks}, case {case}");
                    assert_eq!(metered(&mut used, &name, &paths), fresh, "{at}");
                    // And again, right after the same read.
                    assert_eq!(metered(&mut used, &name, &paths), fresh, "{at}, again");
                }
            }
        }
        // The marks make the two readings differ, so the earlier one's own
        // state is what's tested.
        assert_eq!(apart, 48, "the readings differed in {apart} of 48 cases");
    }

    /// A metered read, whose words trade places through
    /// [`Tokenizer::kept`] and [`WordSpill`], reads exactly what an
    /// unmetered one does, which never trades: no plan is changed on the
    /// way in or out. The vocabularies run from a few hundred words to
    /// thousands, past both tables, and some words have more tokens than
    /// a [`WordSpill`] entry holds in place. What each read is charged is
    /// pinned too.
    #[test]
    fn a_metered_read_reads_what_an_unmetered_one_does() {
        let unmetered = |tok: &mut Tokenizer, name: &str, paths: &[Vec<String>]| {
            let (mut out, mut ends, mut apart) = (Vec::new(), Vec::new(), Vec::new());
            tok.text(name, &mut out);
            ends.push(out.len());
            paths_apart_with(
                tok,
                paths.iter().map(|p| &p[..]),
                &mut Flat {
                    out: &mut out,
                    ends: &mut ends,
                },
                &mut apart,
            );
            out
        };
        let pinned = |extras: Extras| {
            EXTRAS.set(extras);
            let mut checked = 0;
            let mut charged = 0u64;
            let mut tok = Tokenizer::default();
            for case in 0..48u64 {
                let (name, mut paths) = colliding(case * 7 + 1);
                // Words of many parts, each with more tokens than an entry
                // holds in place, and distinct numbers past every table.
                paths.extend((0..3_000u64).map(|i| {
                    vec![
                        format!("a{}b{}c{}d", i % 97, i % 89, i % 83),
                        format!("{}", i * 7 + case),
                    ]
                }));
                let (work, cold, metered_out) = metered(&mut tok, &name, &paths);
                if work > crate::core::BUDGET {
                    continue;
                }
                checked += 1;
                charged = charged.wrapping_mul(1_000_003).wrapping_add(work);
                charged = charged.wrapping_mul(1_000_003).wrapping_add(cold);
                let plain = unmetered(&mut Tokenizer::default(), &name, &paths);
                assert_eq!(metered_out, plain, "case {case}");
            }
            assert!(checked >= 24, "only {checked} cases fit the budget");
            // Every case's work and cold work, folded, so no word is lost from
            // a table and planned, or charged, again (last changed for the
            // extra tokens, X-filter19-fix-c).
            assert_eq!(checked, 48);
            charged
        };
        // As version 11 of the core was charged, and with what's read since.
        assert_eq!(pinned(Extras::Spelled), 14_910_903_126_563_065_138);
        assert_eq!(pinned(Extras::All), 7_673_867_513_069_609_865);
    }

    /// What a read is charged decides what's too large to judge, so how the
    /// work is done never changes it. These are the charges of version 11 of
    /// the core, as numbers: work and cold work in the joined reading, then
    /// in the earlier one. Reading more since is charged on top, only where
    /// there's more to read ([`reading_more_only_adds_charges`]).
    #[test]
    fn a_read_is_charged_what_it_was() {
        type Row = (&'static str, &'static [&'static [&'static str]], [u64; 4]);
        let rows: &[Row] = &[
            ("garden road.2024", &[], [756, 680, 756, 680]),
            ("été", &[], [974, 1330, 974, 1330]),
            ("é        a", &[], [1696, 3614, 1696, 3614]),
            ("é - _ . , ! ( ) [ ] a", &[], [4574, 7024, 4574, 7024]),
            ("é. / . / a", &[], [2234, 3614, 2234, 3614]),
            ("é@@@@@@@@ $$$$ @ $", &[], [1947, 6052, 1947, 6052]),
            ("лето дорога сезон лето", &[], [4991, 8058, 4991, 8058]),
            ("ⅷ ㎏ ﬁ é e\u{301}", &[], [3988, 4720, 3988, 4720]),
            ("gar\u{605}den ro\u{605}ad", &[], [4010, 4486, 3846, 4902]),
            (
                "gar\u{605}den1road2\u{605}garden3road",
                &[],
                [5420, 8860, 5196, 9216],
            ),
            ("\u{605} \u{605} \u{605}é", &[], [2275, 2162, 1345, 2162]),
            ("g4rden r0ad 1l1 é", &[], [5707, 6924, 5707, 6924]),
            ("2@2gardenroad2@2road é", &[], [4477, 7602, 4477, 7602]),
            (
                "né",
                &[&["été", "a.  é"], &["été", "b /é"], &["лето", "a.  é"]],
                [5974, 9606, 5974, 9606],
            ),
            (
                "name",
                &[&["gar\u{605}den", "é  1"], &["gar\u{605}den", "é  2"]],
                [5446, 6134, 5376, 6342],
            ),
            // Two characters a table's length apart, which trade places.
            (
                "é \u{8E9} é \u{8E9} é \u{8E9}",
                &[],
                [1962, 4316, 1962, 4316],
            ),
            (
                "é \u{820} \u{820} \u{820} \u{820}",
                &[],
                [1991, 3092, 1991, 3092],
            ),
        ];
        let owned = |paths: &[&[&str]]| -> Vec<Vec<String>> {
            paths
                .iter()
                .map(|p| p.iter().map(|s| s.to_string()).collect())
                .collect()
        };
        // On a new tokenizer, and on one that has read all the rest.
        let (mut joined, mut split) = (Tokenizer::default(), Tokenizer::splitting());
        let mut charges = |name: &str, paths: &[Vec<String>]| {
            let (work, cold, _) = metered(&mut Tokenizer::default(), name, paths);
            let (split_work, split_cold, _) = metered(&mut Tokenizer::splitting(), name, paths);
            let found = [work, cold, split_work, split_cold];
            let (work, cold, _) = metered(&mut joined, name, paths);
            let (split_work, split_cold, _) = metered(&mut split, name, paths);
            assert_eq!([work, cold, split_work, split_cold], found, "{name}");
            found
        };
        for extras in [Extras::Spelled, Extras::All] {
            EXTRAS.set(extras);
            for (name, paths, charged) in rows {
                assert_eq!(charges(name, &owned(paths)), *charged, "{name} {paths:?}");
            }
        }
        // More to read in these, or to look at.
        for (name, before, now) in [
            (
                "@ $ @ $ y o @ é",
                [3260, 5376, 3260, 5376],
                [3678, 5376, 3678, 5376],
            ),
            (
                "g a r d e n é r 0 a d",
                [5141, 8932, 5141, 8932],
                [5990, 8932, 5990, 8932],
            ),
            (
                "x g 4 r d e n x",
                [2019, 1696, 2019, 1696],
                [2745, 1696, 2745, 1696],
            ),
            (
                "road / x g 4 r d e n 2 é",
                [6802, 9662, 6802, 9662],
                [7487, 9662, 7487, 9662],
            ),
            (
                "s 0 1 e 0 1",
                [1186, 1272, 1186, 1272],
                [1274, 1272, 1274, 1272],
            ),
        ] {
            EXTRAS.set(Extras::Spelled);
            assert_eq!(charges(name, &[]), before, "{name}");
            EXTRAS.set(Extras::All);
            assert_eq!(charges(name, &[]), now, "{name}");
        }
        // And of many texts made of such pieces, folded into one number.
        let pieces = [
            " ", "  ", ".", "-", "/", "@", "$", "@@@@", "$ ", "a", "y", "1", "garden", "g4rden",
            "2024", "é", "\u{8E9}", "\u{820}", "лето", "\u{437}", "\u{605}", "\u{2065}", "ﬁ", "½",
            "سورة", "1l1",
        ];
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut below = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        let (mut before, mut now) = (0u64, 0u64);
        for _ in 0..4_000 {
            let mut text = |most: usize| -> String {
                (0..below(most))
                    .map(|_| pieces[below(pieces.len())])
                    .collect()
            };
            let name = text(90);
            let paths: Vec<Vec<String>> = (0..3).map(|_| vec![text(6), text(30)]).collect();
            for (extras, folded) in [(Extras::Spelled, &mut before), (Extras::All, &mut now)] {
                EXTRAS.set(extras);
                for n in charges(&name, &paths) {
                    *folded = folded.wrapping_mul(1_000_003).wrapping_add(n);
                }
            }
        }
        assert_eq!(before, 15_249_017_327_288_663_727);
        assert_eq!(now, 3_167_860_963_260_436_076);
    }

    /// Texts read into [`Blocks`] are the ones read into one buffer,
    /// however many blocks they take, and again once it's emptied. No block
    /// grows past what it began with.
    #[test]
    fn blocks_hold_the_texts_one_buffer_does() {
        let mut blocks = Blocks::default();
        let long = "word ".repeat(700);
        for files in [0, 1, 3, 400, 20_000, 5] {
            let paths: Vec<Vec<String>> = (0..files)
                .map(|i| match i % 97 {
                    0 => vec![],
                    1 => vec![long.clone()],
                    2 => vec![format!("disc {}", i / 50), String::new()],
                    _ => vec![format!("disc {}", i / 50), format!("track {i}.flac")],
                })
                .collect();
            let of = || paths.iter().map(|p| &p[..]);
            let (mut out, mut ends) = (Vec::new(), vec![0]);
            let (mut one, mut other) = (Vec::new(), Vec::new());
            let flat = &mut Flat {
                out: &mut out,
                ends: &mut ends,
            };
            let read = read_whole("name", of(), flat, &mut one);
            blocks.clear();
            let again = read_whole("name", of(), &mut blocks, &mut other);
            assert_eq!((read.work, read.marks), (again.work, again.marks));
            assert_eq!(one, other);
            assert_eq!(blocks.len(), files + 1);
            assert_eq!(blocks.total(), out.len());
            for (text, w) in blocks.iter().zip(ends.windows(2)) {
                assert_eq!(text, &out[w[0]..w[1]]);
            }
            assert_eq!(blocks.full.len() > 1, files == 20_000);
            assert!(blocks.last.capacity() <= BLOCK);
        }
    }

    /// The most any text here gives of [`most_tokens`], in either reading,
    /// in percent: [`Sink::begin`] makes room for that many, so a text
    /// never moves its block.
    fn share_of_most(texts: impl Iterator<Item = String>) -> usize {
        let mut toks = [Tokenizer::default(), Tokenizer::splitting()];
        let mut out = Vec::new();
        let mut most = 0;
        for t in texts {
            for tok in &mut toks {
                out.clear();
                tok.text(&t, &mut out);
                most = most.max(out.len() * 100 / most_tokens(t.len()));
            }
        }
        most
    }

    /// Every character that's written out as several, alone, in a run, as
    /// words and inside words, keeps to [`most_tokens`].
    #[test]
    fn a_text_gives_at_most_the_tokens_room_is_made_for() {
        let long = (0..=u32::from(char::MAX))
            .filter_map(char::from_u32)
            .filter(|c| c.nfkd().nth(2).is_some())
            .chain([
                'a', '1', 'l', '\u{fff0}', '\u{24d0}', '\u{4e2d}', '\u{430}', '-', '.',
            ]);
        let texts = long.flat_map(|c| {
            let run: String = [c; 12].iter().collect();
            let words = format!("{c} ").repeat(60);
            [
                c.to_string(),
                run.repeat(5),
                words,
                format!("ab{c}cd{c}1{c} ").repeat(20),
            ]
        });
        let most = share_of_most(texts);
        assert!(most <= 100, "{most} %");
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(4000))]

        #[test]
        fn a_text_keeps_to_the_tokens_room_is_made_for(
            text in proptest::prop_oneof![
                "\\PC{0,600}",
                "([a-e0-4lo$@. _-]|\u{fff0}|\u{430}|\u{fb03}|\u{24d0}|\u{fdfa}){0,600}",
            ],
        ) {
            let most = share_of_most(std::iter::once(text));
            proptest::prop_assert!(most <= 100, "{most} %");
        }

        /// What a read has made since version 11 of the core only adds
        /// tokens and work of reading the text: none where no three
        /// characters stand on their own in a row and no spelling runs on
        /// over the end of a word. (A judgment can still cost less, where a
        /// hold comes before the classifier is asked.)
        #[test]
        fn reading_more_only_adds_charges(
            pieces in proptest::collection::vec((
                proptest::sample::select(vec![
                    "a", "g", "x", "y", "4", "0", "2", "@", "$", "garden", "g4rden", "years", "2024",
                    "é", "лето", "\u{437}", "\u{1D00}", "\u{D7}", "\u{6F6}", "\u{605}", "gar\u{605}den",
                ]),
                proptest::sample::select(vec![" ", " ", " ", ".", "-", "/", ""]),
            ), 0..24),
        ) {
            let text: String = pieces.iter().map(|(p, gap)| format!("{p}{gap}")).collect();
            for new in [Tokenizer::default, Tokenizer::splitting] {
                let read = |extras| {
                    EXTRAS.set(extras);
                    metered(&mut new(), &text, &[])
                };
                let (before, now) = (read(Extras::Spelled), read(Extras::All));
                proptest::prop_assert!(now.0 >= before.0 && now.1 == before.1, "{text:?}");
                let mut left = now.2.clone();
                for t in &before.2 {
                    let at = left.iter().position(|l| l == t);
                    proptest::prop_assert!(at.is_some(), "{text:?} {t:?}");
                    left.remove(at.unwrap());
                }
                proptest::prop_assert!(left.iter().all(Token::extra), "{text:?}");
                // Words of two characters or more, apart from each other.
                let lone = pieces.iter().any(|(p, gap)| p.chars().count() < 2 || gap.is_empty());
                if !lone {
                    proptest::prop_assert_eq!(now, before, "{:?}", text);
                }
            }
        }
    }

    /// So is a read of many signs, and one that passes its limit between
    /// two words.
    #[test]
    fn long_runs_between_words_are_charged_what_they_were() {
        let signs = format!("é {}", "@ ".repeat(70));
        let charges = |mut tok: Tokenizer| {
            let (work, cold, _) = metered(&mut tok, &signs, &[]);
            [work, cold]
        };
        assert_eq!(charges(Tokenizer::default()), [2_689, 44_322]);
        assert_eq!(charges(Tokenizer::splitting()), [2_689, 44_322]);
        let stopped = |mut tok: Tokenizer| {
            tok.meter(2_000);
            tok.text(&format!("é{}garden", " ".repeat(1_000)), &mut Vec::new());
            assert!(tok.over());
            tok.work()
        };
        assert_eq!(stopped(Tokenizer::default()), 2_043);
        assert_eq!(stopped(Tokenizer::splitting()), 2_043);
    }

    /// The earlier reading's tokenizer is kept per thread: a split read
    /// that trades reuses its tables, reads and is charged exactly as on
    /// a new tokenizer, and leaves it unmetered for the next caller, even
    /// one that started a meter of its own.
    #[test]
    fn the_splitting_tokenizer_is_kept_and_left_unmetered() {
        // Distinct numbers past the cache, so the read trades.
        let paths: Vec<Vec<String>> = (0..3_000u32)
            .map(|i| vec!["disc".into(), format!("{i}")])
            .collect();
        let read = |out: &mut Vec<Token>, ends: &mut Vec<usize>| {
            read_split(
                "name",
                paths.iter().map(|p| &p[..]),
                &mut Flat { out, ends },
            )
        };
        let fresh = {
            let (mut out, mut ends) = (Vec::new(), Vec::new());
            let m = read_with(
                &mut Tokenizer::splitting(),
                "name",
                paths.iter().map(|p| &p[..]),
                &mut Flat {
                    out: &mut out,
                    ends: &mut ends,
                },
                &mut Vec::new(),
            );
            (m.work, out, ends)
        };
        assert!(fresh.0.is_some(), "within the budget");
        let mut kept_at = None;
        for _ in 0..3 {
            let (mut out, mut ends) = (Vec::new(), Vec::new());
            let m = read(&mut out, &mut ends);
            assert_eq!((m.work, out, ends), fresh);
            let at = with_splitting(|t| {
                assert!(!t.kept.is_empty(), "the read traded");
                assert_eq!(t.limit, 0, "unmetered after a read");
                t.kept.as_ptr()
            });
            assert_eq!(*kept_at.get_or_insert(at), at, "the table is reused");
        }
        // A caller's own meter doesn't outlive its call.
        with_splitting(|t| t.meter(1));
        with_splitting(|t| {
            assert_eq!(t.limit, 0);
            let mut out = Vec::new();
            t.text("still read whole", &mut out);
            assert_eq!(out.len(), 3);
        });
    }

    fn plan_of(word: &str) -> Plan {
        let mut plan = Plan::default();
        plan.word.push_str(word);
        plan.word.make_ascii_lowercase();
        make_plan(&mut plan, u32::MAX, &mut String::new(), &mut String::new());
        plan.key.push_str(word);
        plan
    }

    fn same_plan(a: &Plan, b: &Plan) -> bool {
        a.key == b.key
            && a.tokens == b.tokens
            && a.advance == b.advance
            && a.letter == b.letter
            && a.empty == b.empty
    }

    /// Words whose hashes are equal share a chain: each is found, and
    /// comes back whole, whether it's the chain's first, middle or last;
    /// the others stay found.
    #[test]
    fn a_word_spill_chain_keeps_each_word() {
        let words = ["alpha", "a1b2c3d4e5", "z"];
        for gone in 0..words.len() {
            let mut spill = WordSpill::default();
            for w in words {
                spill.put_hashed(&plan_of(w), 7);
            }
            let at = spill.find_hashed(words[gone], 7).expect("kept");
            let mut back = Plan::default();
            spill.take(at, &mut back, 3);
            assert!(same_plan(&back, &plan_of(words[gone])), "{}", words[gone]);
            assert_eq!(back.round, 3);
            for (i, w) in words.iter().enumerate() {
                assert_eq!(spill.find_hashed(w, 7).is_some(), i != gone, "{w}");
            }
            // Its entry is reused.
            spill.put_hashed(&plan_of("again"), 7);
            assert_eq!(
                spill.entries.iter().map(Vec::len).sum::<usize>(),
                words.len()
            );
            assert!(spill.find_hashed("again", 7).is_some());
        }
    }

    /// Plans with more tokens than an entry holds in place keep them all,
    /// and their buffer is reused after [`WordSpill::clear`].
    #[test]
    fn a_word_spill_keeps_long_plans_and_clears() {
        let mut spill = WordSpill::default();
        let long = plan_of("a1b2c3d4e5f6");
        assert!(long.tokens.len() > STASHED_TOKENS);
        let short = plan_of("hello");
        spill.put(&long);
        spill.put(&short);
        for p in [&long, &short] {
            let at = spill.find(&p.key).expect("kept");
            let mut back = plan_of("stale");
            spill.take(at, &mut back, 1);
            assert!(same_plan(&back, p), "{}", p.key);
        }
        assert!(spill.is_empty());
        spill.put(&long);
        spill.clear();
        assert!(spill.is_empty() && spill.find(&long.key).is_none());
        spill.put(&long);
        assert_eq!(spill.long.len(), 1, "the buffer is reused");
        // Room past what's kept between reads is freed.
        for i in 0..3 * STASH_KEPT {
            spill.put(&plan_of(&format!("w{i}")));
        }
        spill.clear();
        assert!(spill.entries.capacity() <= STASH_KEPT);
    }

    fn toks(text: &str) -> Vec<Token> {
        let mut out = Vec::new();
        tokens(text, &mut out);
        out
    }

    /// `long_words_read_in_parts`' minimal failing case on main: a word
    /// whose head and tail are the same reads as its three parts, the
    /// repeated one at both ends (X-flake-normalize-tpdb).
    #[test]
    fn a_glued_word_whose_ends_repeat_reads_in_parts() {
        let t = toks("y0y");
        let y = term_hash("y");
        let at = |pos| {
            t.iter()
                .find(|t| t.pos == pos && t.num().is_none() && t.hash == y)
        };
        assert!(at(0).is_some(), "{t:?}");
        assert!(t.iter().any(|t| t.pos == 1 && t.num() == Some(0)), "{t:?}");
        assert!(at(2).is_some(), "{t:?}");
    }

    proptest::proptest! {
        /// A word is read in parts at its letter/digit boundaries however
        /// long it is: the same parts, side by side, as with spaces
        /// between them.
        #[test]
        fn long_words_read_in_parts(
            head in "[g-z]{1,80}",
            num in 0u16..1000,
            tail in "[g-z]{1,40}",
        ) {
            let glued = format!("{head}{num}{tail}");
            let t = toks(&glued);
            let at = |w: &str| {
                let h = term_hash(w);
                t.iter().find(|t| t.hash == h).map(|t| t.pos)
            };
            let n = t.iter().find(|t| t.num() == Some(num)).map(|t| t.pos);
            // The tail is looked for after the number: when it's the same
            // word as the head (`y0y`), `at` finds the head first
            // (X-flake-normalize-tpdb).
            let after = |w: &str| {
                let h = term_hash(w);
                t.iter().find(|t| t.pos > 1 && t.hash == h).map(|t| t.pos)
            };
            proptest::prop_assert_eq!(at(&head), Some(0), "{}", glued);
            proptest::prop_assert_eq!(n, Some(1), "{}", glued);
            proptest::prop_assert_eq!(after(&tail), Some(2), "{}", glued);
            // The whole word too, at the first part's position.
            proptest::prop_assert_eq!(at(&glued), Some(0), "{}", glued);
            if glued.len() > 32 {
                let text = format!("x {glued}.y");
                proptest::prop_assert!(long_mixed(&text), "{}", text);
            }
        }

        /// An info hash in hex is one token, the whole of it.
        #[test]
        fn hex_hashes_read_whole(h in "[0-9a-f]{40}|[0-9A-F]{64}") {
            let t = toks(&h);
            proptest::prop_assert_eq!(t.len(), 1);
            proptest::prop_assert_eq!(t[0].hash, term_hash(&h.to_ascii_lowercase()));
            proptest::prop_assert!(!long_mixed(&h));
        }
    }

    /// A word of any length yields at most the cap's tokens, and the
    /// buffer holding them stays within twice that.
    #[test]
    fn a_long_word_stays_within_the_cap() {
        for word in [
            "a1".repeat(MAX_TOKENS),
            "b2c".repeat(MAX_TOKENS / 2),
            "d".repeat(1 << 21),
        ] {
            let t = toks(&word);
            assert!(t.len() <= MAX_TOKENS, "{}", t.len());
            assert!(t.capacity() <= 2 * MAX_TOKENS + 2, "{}", t.capacity());
        }
        // In a metered read, a word that can't fit the budget is over
        // before it's planned.
        let word = "a1".repeat(crate::core::BUDGET as usize / 4);
        let (mut out, mut ends, mut apart) = (Vec::new(), Vec::new(), Vec::new());
        let read = read_whole(
            &word,
            std::iter::empty::<&[String]>(),
            &mut Flat {
                out: &mut out,
                ends: &mut ends,
            },
            &mut apart,
        );
        assert!(read.work.is_none());
        assert!(out.capacity() <= 2 * MAX_TOKENS + 2, "{}", out.capacity());
    }

    #[test]
    fn long_mixed_finds_long_words_with_digits_or_signs() {
        assert!(!long_mixed("Some.Movie.2024.1080p.x264-GRP"));
        assert!(!long_mixed(&"a".repeat(80)));
        assert!(!long_mixed(&format!("{}.mkv", "ab12".repeat(8))));
        assert!(long_mixed(&format!("{}.mkv", "ab12".repeat(9))));
        assert!(long_mixed(&format!(
            "{}@{}",
            "a".repeat(20),
            "b".repeat(20)
        )));
        // Characters that aren't ASCII may join a word or read as a digit.
        assert!(long_mixed(&format!(
            "{}\u{200b}{}",
            "a".repeat(20),
            "b".repeat(20)
        )));
    }

    fn has(text: &str, word: &str, pos: u32) -> bool {
        let h = term_hash(word);
        toks(text).iter().any(|t| t.hash == h && t.pos == pos)
    }

    #[test]
    fn words_and_positions() {
        assert!(has("Hello.World", "hello", 0));
        assert!(has("Hello.World", "world", 1));
        assert!(has("Héllo_WORLD", "hello", 0));
        assert!(has("ｈｅｌｌｏ", "hello", 0));
    }

    #[test]
    fn letter_digit_split() {
        let t = toks("12ab cd");
        assert_eq!(t[0].num(), Some(12));
        assert!(has("12ab cd", "ab", 1));
        assert!(has("12ab cd", "12ab", 0));
        assert!(has("12ab cd", "cd", 2));
        assert_eq!(toks("1080p")[0].num(), None);
    }

    #[test]
    fn evasions() {
        // Look-alikes: Cyrillic е and о.
        assert!(has("h\u{0435}ll\u{043E}", "hello", 0));
        // Invisible characters don't split.
        assert!(has("hel\u{200B}lo", "hello", 0));
        assert!(has("hel\u{00AD}lo", "hello", 0));
        // Letter-for-number swaps.
        assert!(has("h3ll0 world", "hello", 0));
        assert!(has("he$$@", "hessa", 0));
        assert!(has("he$$@", "he", 0));
        // Spelled out.
        assert!(has("h.e.l.l.o world", "hello", 0));
        assert!(!has("a b", "ab", 0));
    }

    /// The characters outside ASCII the table draws like `letter`.
    fn drawn_like(letter: char) -> impl Iterator<Item = char> {
        let of = move |to: &str| to.chars().eq([letter]);
        let table = confusables::LOOKS.iter();
        table.filter(move |e| of(e.1)).map(|e| e.0)
    }

    /// Those of [`drawn_like`] that end a word in the first reading.
    fn signs(letter: char) -> impl Iterator<Item = char> {
        drawn_like(letter).filter(|c| {
            let mut ops = Vec::new();
            plan_char(*c, &mut ops);
            ops == [Op::End]
        })
    }

    /// Any character of the table, or a digit of another script.
    fn listed() -> impl Strategy<Value = String> {
        let table = confusables::LOOKS.iter().map(|e| e.0);
        let all: Vec<char> = table.chain(confusables::ZEROS.iter().copied()).collect();
        proptest::sample::select(all).prop_map(String::from)
    }

    /// `word` with each of its letters in turn drawn as each letter of
    /// the table that looks like it.
    pub(crate) fn spellings(word: &str) -> impl Iterator<Item = String> {
        let letters: Vec<char> = word.chars().collect();
        (0..letters.len()).flat_map(move |i| {
            let letters = letters.clone();
            drawn_like(letters[i]).filter_map(move |c| {
                // Letters whose own parts are read as they're drawn.
                let mut ops = Vec::new();
                let n = plan_char(c, &mut ops) as u64;
                let read = alike(c, &ops, n).unwrap_or(ops);
                (c.is_alphabetic() && read == [Op::Push(letters[i])]).then(|| {
                    let mut w = letters.clone();
                    w[i] = c;
                    w.into_iter().collect()
                })
            })
        })
    }

    /// `word` with up to two of its letters written as something that stands
    /// for them: a digit, one of another script, a letter or a sign drawn
    /// like them.
    pub(crate) fn writings(word: &str) -> Vec<String> {
        let ways = |l: char| -> Vec<char> {
            let one = l.to_string();
            let digit = digits_for_letters(&one).next();
            let digit = digit.and_then(|d| d.chars().next());
            let other = digit.and_then(|d| char::from_u32(0x0966 + d.to_digit(10)?));
            let drawn = spellings(&one).map(|w| w.chars().next().unwrap());
            let mut ways: Vec<char> = digit.into_iter().chain(other).collect();
            ways.extend(drawn.step_by(9));
            ways.extend(signs(l));
            ways.extend(match l {
                'a' => Some('@'),
                's' => Some('$'),
                _ => None,
            });
            ways
        };
        let letters: Vec<char> = word.chars().collect();
        let mut out = vec![word.to_owned()];
        for i in 0..letters.len() {
            for a in ways(letters[i]) {
                let mut one = letters.clone();
                one[i] = a;
                out.push(one.iter().collect());
                for j in i + 1..letters.len() {
                    for b in ways(letters[j]) {
                        let mut two = one.clone();
                        two[j] = b;
                        out.push(two.iter().collect());
                    }
                }
            }
        }
        out
    }

    /// `word` with each of its letters in turn as a digit it's written
    /// with.
    pub(crate) fn digits_for_letters(word: &str) -> impl Iterator<Item = String> {
        let digit = |l| {
            ('0'..='9')
                .find(|d| leet(*d) == Some(l))
                .or((l == 'l').then_some('1'))
        };
        let letters: Vec<char> = word.chars().collect();
        (0..letters.len()).filter_map(move |i| {
            let mut w = letters.clone();
            w[i] = digit(w[i])?;
            Some(w.into_iter().collect())
        })
    }

    /// `tokens` with the extra ones last, sorted: a row of characters on
    /// their own is read before its words in ASCII text and after them in
    /// other text, which changes nothing.
    fn settled(tokens: &[Token]) -> Vec<Token> {
        let (mut extra, mut all): (Vec<Token>, Vec<Token>) = tokens.iter().partition(|t| t.extra());
        extra.sort_by_key(|t| (t.pos, t.hash, t.stored()));
        all.append(&mut extra);
        all
    }

    /// The extra tokens of `text`: position and hash, or number.
    fn extras(text: &str) -> Vec<Token> {
        let mut out = Vec::new();
        Tokenizer::default().text(text, &mut out);
        out.retain(Token::extra);
        out
    }

    fn reads(text: &str, word: &str, pos: u32) -> bool {
        extras(text)
            .iter()
            .any(|t| (t.pos, t.hash) == (pos, term_hash(word)))
    }

    /// Whatever a letter of a word is drawn like, the word is read, at its
    /// position: by itself, and beside digits and signs.
    #[test]
    fn a_word_is_read_in_every_spelling() {
        let read = |text: &str, pos: u32| {
            let mut out = Vec::new();
            Tokenizer::default().text(text, &mut out);
            let word = term_hash("garden");
            let there = out.iter().any(|t| (t.pos, t.hash) == (pos, word));
            assert!(there, "{text}");
        };
        let signs: Vec<char> = signs('x').collect();
        assert!(!signs.is_empty());
        for spelled in spellings("garden").chain(digits_for_letters("garden")) {
            read(&spelled, 0);
            read(&format!("plain {spelled} plain"), 1);
            read(&format!("{spelled}29"), 0);
            read(&format!("29{spelled}"), 1);
            for s in &signs {
                read(&format!("{spelled}{s}plain"), 0);
                read(&format!("plain{s}{spelled}"), 1);
            }
        }
        // Decimal digits of any script.
        for z in confusables::ZEROS {
            let d = |n: u32| char::from_u32(*z as u32 + n).unwrap();
            let text = format!("{}{}", d(1), d(2));
            let mut out = Vec::new();
            Tokenizer::default().text(&text, &mut out);
            assert!(out.iter().any(|t| t.num() == Some(12)), "{text}");
        }
    }

    /// Every capital outside ASCII whose lowercase the table lists has the
    /// extra readings that lowercase does, one listed itself aside.
    #[test]
    fn capitals_read_as_their_lowercase() {
        let listed = |c| confusables::LOOKS.binary_search_by_key(&c, |e| e.0).is_ok();
        let mut seen = 0;
        for c in ('\u{80}'..=char::MAX).filter(|c| !listed(*c)) {
            let mut lower = c.to_lowercase();
            if let (Some(l), None) = (lower.next(), lower.next())
                && l != c
                && listed(l)
            {
                let of = |c: char| extras(&format!("x{c}z"));
                assert_eq!(of(c), of(l), "{c:?}");
                seen += usize::from(!of(c).is_empty());
            }
        }
        assert!(seen > 30, "{seen}");
    }

    /// Every character of the table reads as its entry says, but for one
    /// whose decomposition is ASCII already, and a decimal digit, read as
    /// its value.
    #[test]
    fn the_whole_table_is_read() {
        for &(c, to) in confusables::LOOKS {
            let mut ops = Vec::new();
            let n = plan_char(c, &mut ops) as u64;
            let read: String = alike(c, &ops, n)
                .unwrap_or(ops)
                .iter()
                .filter_map(|o| match o {
                    Op::Push(l) => Some(*l),
                    _ => None,
                })
                .collect();
            let zero = confusables::ZEROS.partition_point(|z| *z <= c);
            let digit = zero > 0 && c as u32 - (confusables::ZEROS[zero - 1] as u32) < 10;
            // Only what the parts are drawn like.
            let parts = std::iter::once(c).nfkd().ne([c]);
            assert!(read.is_ascii() && !read.is_empty(), "{c:?} {read}");
            assert!(read == to || digit || parts, "{c:?} {read} {to}");
        }
    }

    #[test]
    fn the_table_of_letters_is_unicodes() {
        for c in '\0'..=char::MAX {
            assert_eq!(alphabetic(c), c.is_alphabetic(), "{c:?}");
        }
    }

    /// Each kind is stored apart from the others and reads back.
    #[test]
    fn every_kind_reads_back_as_it_was_stored() {
        let numbers = (0..1000).flat_map(|n| [Kind::Number(n), Kind::ExtraNumber(n)]);
        let ends = (-FURTHEST..=FURTHEST).map(Kind::ExtraEnd);
        for kind in numbers.chain(ends).chain([Kind::Word, Kind::Extra]) {
            let (pos, hash) = (0, 0);
            assert_eq!(Kind::from_stored(Token { pos, hash, kind }.stored()), kind);
        }
    }

    /// A word spelled out letter by letter reads as it does whole, in every
    /// spelling of its letters, whatever stands between them.
    #[test]
    fn a_spelled_out_word_is_read_in_every_spelling() {
        let word = term_hash("garden");
        for spelled in spellings("garden").chain(digits_for_letters("garden")) {
            for gap in [" ", ".", " - ", "_"] {
                let letters: Vec<String> = spelled.chars().map(String::from).collect();
                let text = format!("plain{gap}{}{gap}plain", letters.join(gap));
                let mut out = Vec::new();
                Tokenizer::default().text(&text, &mut out);
                assert!(out.iter().any(|t| (t.pos, t.hash) == (1, word)), "{text}");
            }
        }
        // At its own place beside a digit, not the digit's.
        for spelled in spellings("garden").step_by(9) {
            let letters: Vec<String> = spelled.chars().map(String::from).collect();
            for text in [
                format!("1.{}", letters.join(".")),
                format!("1.{}.1", letters.join(".")),
            ] {
                let mut out = Vec::new();
                Tokenizer::default().text(&text, &mut out);
                let places: Vec<u32> = out
                    .iter()
                    .filter(|t| t.hash == word)
                    .map(|t| t.pos)
                    .collect();
                assert!(
                    !places.is_empty() && places.iter().all(|p| *p == 1),
                    "{text}"
                );
            }
        }
        // As its letters are drawn, and as the first reading has them.
        let mut seen = 0;
        for &(c, _) in confusables::LOOKS {
            let mut ops = Vec::new();
            let n = plan_char(c, &mut ops) as u64;
            if let ([Op::Push(first)], Some([Op::Push(drawn)])) =
                (&ops[..], alike(c, &ops, n).as_deref())
                && [first, drawn].iter().all(|l| l.is_ascii_alphabetic())
            {
                for l in [first, drawn] {
                    assert!(
                        reads(&format!("g.{c}.r.d.3.n"), &format!("g{l}rden"), 0),
                        "{c:?}"
                    );
                }
                seen += 1;
            }
        }
        assert!(seen > 10, "{seen}");
        // Signs that stand for a letter, in their own place, and signs that
        // only stand between words.
        for (text, word) in [
            ("g l 4 s s @ plain", "glass"),
            ("g 4 r d e n $ plain", "garden"),
            ("g @ r d e n", "garden"),
            ("g l a $ s", "glass"),
            ("@ b b a", "abba"),
        ] {
            assert!(reads(text, word, 0), "{text}");
        }
    }

    /// A spelled-out word is read at its own place beside another character
    /// on its own, before it, after it or both.
    #[test]
    fn a_spelled_out_word_is_read_beside_another_character() {
        for spelled in spellings("garden")
            .chain(digits_for_letters("garden"))
            .step_by(3)
        {
            let letters: Vec<String> = spelled.chars().map(String::from).collect();
            let word = letters.join(" ");
            for c in ["x", "4", "2"] {
                for (text, pos) in [
                    (format!("{c} {word}"), 1),
                    (format!("{word} {c}"), 0),
                    (format!("{c} {word} {c}"), 1),
                    (format!("plain {c} {word} {c} plain"), 2),
                ] {
                    // As its own word, or as the start of the row it's in.
                    let mut out = Vec::new();
                    Tokenizer::default().text(&text, &mut out);
                    let found: Vec<u32> = out
                        .iter()
                        .filter(|t| t.hash == term_hash("garden"))
                        .map(|t| t.pos)
                        .collect();
                    assert!(found.contains(&pos), "{text} {found:?}");
                }
            }
        }
        // However many of its characters are digits.
        for (word, spelled) in [
            ("garden", "g a r d e n"),
            ("lexa", "l 3 x 4"),
            ("golden", "g 0 l d 3 n"),
            ("rolea", "r 0 l 3 4"),
        ] {
            for c in ["x", "4", "@"] {
                for (text, pos) in [
                    (format!("{c} {spelled}"), u32::from(c != "@")),
                    (format!("{spelled} {c}"), 0),
                    (format!("{c} {spelled} {c}"), u32::from(c != "@")),
                ] {
                    assert!(reads(&text, word, pos), "{text} {:?}", extras(&text));
                }
            }
        }
    }

    /// So is a word that marks a number as an age.
    #[test]
    fn a_spelled_out_age_is_read_beside_another_character() {
        for text in ["12 x y 3 a r s", "12 y 3 a r s x", "12 x y e 4 r s x"] {
            // In its own place, whichever its characters are in the row.
            let years = term_hash("years");
            let at = 5 + u32::from(text.starts_with("12 x"));
            let found = extras(text)
                .iter()
                .any(|t| (t.pos, t.hash, t.kind) == (at, years, Kind::ExtraEnd(4)));
            assert!(found, "{text} {:?}", extras(text));
        }
    }

    /// A row that spells a number is left whole: a season or episode, a
    /// date, a version, a resolution.
    #[test]
    fn a_spelled_out_number_is_left_whole() {
        for number in [
            "s01e02",
            "s1",
            "season1",
            "season01episode02",
            "ep12",
            "vol3",
            "part2",
            "12jan2024",
            "2024mar05",
            "3rd",
            "20241223",
            "v12",
            "v1b2",
            "ver2",
            "version10",
            "1080p",
            "720i",
            "4k",
            "1920x1080",
            "60fps",
            "s01e01e02",
            "1stjan",
            "season2",
            "episode28",
            "march8",
            "version26",
            "15thmay",
            "5thjan1",
            "eps01",
            "10beta",
            "v10beta1",
            "v10alpha1",
            "mon1jan",
            "season1e1",
            "s1ep1",
            "s1@e1",
        ] {
            assert!(numbered(number.replace('@', "").as_bytes()), "{number}");
            let letters: Vec<String> = number.chars().map(String::from).collect();
            for gap in [" ", ".", "-"] {
                let text = format!("plain {} plain", letters.join(gap));
                let read = |kind| {
                    EXTRAS.set(kind);
                    extras(&text)
                };
                assert_eq!(read(Extras::All), read(Extras::Spelled), "{text}");
            }
        }
        for word in [
            "garden", "g4rden", "xg4rden", "1garden2", "", "l3x4", "l3x4x", "4l3x4x", "0garden",
            "g0ld3n",
        ] {
            assert!(!numbered(word.as_bytes()), "{word}");
        }
    }

    /// A row of characters is read by itself.
    #[test]
    fn a_row_is_read_by_itself() {
        for n in [7, 33, MAX_PLANNED_BYTES] {
            let word = format!("garden{}", "b".repeat(n - 6));
            let letters: Vec<String> = word
                .replacen('a', "4", 1)
                .chars()
                .map(String::from)
                .collect();
            assert!(reads(&letters.join("."), &word, 0), "{n}");
        }
    }

    /// Whatever a row makes past the most a text keeps, the text is cut.
    #[test]
    fn a_row_past_the_cap_cuts_the_text() {
        let row = "\u{436} g 4 r d 3 n";
        let mut alone = Vec::new();
        Tokenizer::default().text(row, &mut alone);
        assert!(alone.iter().any(Token::extra));
        for left in 0..=alone.len() {
            let text = format!("{}{row}", "xx ".repeat(MAX_TOKENS - left));
            let mut tok = Tokenizer::default();
            tok.meter(u64::MAX / 2);
            tok.text(&text, &mut Vec::new());
            assert_eq!(tok.over(), left < alone.len(), "{left}");
        }
    }

    /// A read that stops past its budget leaves no row to the next text.
    #[test]
    fn a_row_cut_short_is_left_out_of_the_next_text() {
        let mut whole = Tokenizer::default();
        whole.meter(crate::core::BUDGET);
        whole.text("\u{436} g 4 r plain", &mut Vec::new());
        for limit in 1..whole.work {
            let mut tok = Tokenizer::default();
            tok.meter(limit);
            tok.text("\u{436} g 4 r plain", &mut Vec::new());
            tok.meter(crate::core::BUDGET);
            let mut out = Vec::new();
            tok.text("\u{436} d e n", &mut out);
            assert!(out.iter().all(|t| !t.extra()), "{limit}");
        }
    }

    /// Characters on their own in ordinary names stay as they are.
    #[test]
    fn ordinary_names_keep_their_lone_characters() {
        for text in [
            "R 2 D 2",
            "1 2 3 4",
            "s 0 1 e 0 2",
            "1.2.3",
            "R.E.M.",
            "S.O.S.",
        ] {
            assert_eq!(extras(text), [], "{text}");
        }
    }

    /// A character that both goes on a word and ends one does so in both
    /// readings at the same step.
    #[test]
    fn a_character_of_several_steps_reads_in_step() {
        let spelled = spellings("garde").next().unwrap();
        let mut seen = 0;
        for c in '\u{80}'..=char::MAX {
            let mut ops = Vec::new();
            plan_char(c, &mut ops);
            let on: String = ops
                .iter()
                .map_while(|o| match o {
                    Op::Push(l) if l.is_ascii_lowercase() => Some(*l),
                    _ => None,
                })
                .collect();
            if on.is_empty() || !matches!(ops.get(on.len()), Some(Op::End)) {
                continue;
            }
            let text = format!("{spelled}{c}");
            assert!(reads(&text, &format!("garde{on}"), 0), "{text}");
            assert!(!reads(&text, "garde", 0), "{text}");
            seen += 1;
        }
        assert!(seen > 10, "{seen}");
    }

    /// A look-alike spelling that splits into more or fewer words than the
    /// first reading stands next to the words on both sides.
    #[test]
    fn a_look_alike_spelling_keeps_its_neighbours() {
        // Fewer: a sign drawn like a letter.
        for s in ('a'..='z').flat_map(|l| drawn_like(l).map(move |c| (l, c))) {
            let (l, c) = s;
            let mut ops = Vec::new();
            plan_char(c, &mut ops);
            if ops != [Op::End] {
                continue;
            }
            // Read as two words, between one at 0 and one at 3.
            let (text, word) = (format!("a gar{c}en b"), format!("gar{l}en"));
            assert!(reads(&text, &word, 1) && reads(&text, &word, 2), "{text}");
        }
        // More: a digit of another script. Read as one word, between one
        // at 0 and one at 2.
        for z in confusables::ZEROS {
            let d = char::from_u32(*z as u32 + 6).unwrap();
            for text in [format!("a p{d}garden b"), format!("a garden{d}p b")] {
                let mut out = Vec::new();
                Tokenizer::default().text(&text, &mut out);
                if out.iter().any(|t| !t.extra() && t.pos == 3) {
                    // Read as a digit already.
                    continue;
                }
                assert!(reads(&text, "garden", 1), "{text}");
            }
        }
    }

    /// A word of the look-alike spelling that the first reading has at the
    /// same place isn't repeated.
    #[test]
    fn a_word_read_already_is_no_extra() {
        let mut texts = Vec::new();
        for o in drawn_like('o').filter(|c| c.is_alphabetic()) {
            texts.extend([format!("garden2{o}"), format!("{o}2garden")]);
        }
        // Where the spelling also stands a word further back.
        texts.extend(signs('x').map(|s| format!("a garden2{s}3")));
        for text in &texts {
            assert!(toks(text).iter().any(|t| t.hash == term_hash("garden")));
            assert!(
                extras(text).iter().all(|t| t.hash != term_hash("garden")),
                "{text}"
            );
        }
    }

    /// Each word that stands beside a number is one, before it, after it,
    /// by itself and beside each other word; so is each shape.
    #[test]
    fn every_word_beside_a_number_is_known() {
        let words = "season episode eps ep vol volume part pt disc disk cd dvd chapter ch no \
                     version ver rev build alpha beta rc st nd rd th fps am pm hd bit january \
                     february march april june july august september october november december \
                     jan feb mar apr may jun jul aug sept sep oct nov dec mon wed fri sun";
        let words: Vec<&str> = words.split_whitespace().collect();
        assert_eq!(
            (b'a'..=b'z').map(|b| beside(b).len()).sum::<usize>(),
            words.len()
        );
        let is = |row: String| assert!(numbered(row.as_bytes()), "{row}");
        for w in &words {
            is(w.to_string());
            is(format!("{w}10"));
            is(format!("10{w}"));
            for other in &words {
                is(format!("{w}{other}"));
                is(format!("{w}4{other}"));
            }
            assert!(!numbered(format!("q{w}1").as_bytes()), "{w}");
            assert!(!numbered(format!("1{w}q").as_bytes()), "{w}");
        }
        let shapes = "1 s1 e1 s1e 1e 1e1 s1e1 s1e1e s1e1e1 s1e1p s1e1i v1 v1a v1b v1a1 v1b1 \
                      v1r1 1p 1i 1k 1x1 1x1p 1x1i";
        assert_eq!(shapes.split_whitespace().count(), SHAPES.len());
        for shape in shapes.split_whitespace() {
            is(shape.to_string());
            is(shape.replace('1', "10"));
            if shape.starts_with('1') {
                is(format!("may{shape}"));
            }
        }
    }

    /// Words one after the other are found however they split, as trying
    /// every split finds them.
    #[test]
    fn words_beside_a_number_are_found_however_they_split() {
        fn every_split(run: &str) -> bool {
            run.is_empty()
                || (1..=run.len()).any(|n| {
                    beside(run.as_bytes()[0]).contains(&&run[..n]) && every_split(&run[n..])
                })
        }
        let pieces = [
            "ep", "eps", "sep", "sept", "s", "t", "th", "h", "no", "nov", "ver", "mar", "e", "p",
        ];
        let mut found = 0;
        for case in 0..pieces.len().pow(4) {
            let piece = |k: u32| pieces[case / pieces.len().pow(k) % pieces.len()];
            let run: String = (0..4).map(piece).collect();
            let is = all_beside(run.as_bytes());
            assert_eq!(is, every_split(&run), "{run}");
            found += usize::from(is);
        }
        assert!(found > 1_000, "{found}");
        assert!(all_beside("eps".repeat(MAX_PLANNED_BYTES / 3).as_bytes()));
    }

    /// A sign among a number's characters is a letter of it, or none.
    #[test]
    fn a_number_with_signs_is_left_whole() {
        for text in [
            "m @ y 1",
            "j @ n 1 4",
            "p @ r t 1",
            "1 $ t j a n",
            "s 1 @ e 1",
            "m a @ y 1",
        ] {
            let read = |kind| {
                EXTRAS.set(kind);
                extras(text)
            };
            assert_eq!(read(Extras::All), read(Extras::Spelled), "{text}");
        }
    }

    /// Each word is found where it stands, and only there; an extra one
    /// isn't.
    #[test]
    fn seen_words_are_found_by_their_place() {
        let mut seen = Seen::default();
        for places in [
            &[][..],
            &[0],
            &[7],
            &[3, 3, 9, 4, 3, 9],
            &[5, 0, 5, 2],
            &[u32::MAX, u32::MAX - 2],
        ] {
            let tokens: Vec<Token> = places
                .iter()
                .enumerate()
                .map(|(i, p)| Token::new(*p, &format!("w{i}")))
                .chain(places.iter().map(|p| Token::new(*p, "extra").as_extra()))
                .collect();
            seen.fill(&tokens);
            let around = |p: &u32| [-2, -1, 0, 1, 2, 3].map(|d| i64::from(*p) + d);
            for at in places
                .iter()
                .flat_map(around)
                .chain([i64::MIN / 2, -1, 0, 1])
            {
                let words = |t: &&Token| !t.extra() && i64::from(t.pos) == at;
                let there: Vec<u64> = tokens.iter().filter(words).map(|t| t.hash).collect();
                assert_eq!(seen.at(at), there, "{places:?} at {at}");
            }
        }
    }

    /// One the first reading has at another place than the spelling does is.
    #[test]
    fn a_word_read_elsewhere_is_an_extra() {
        let mut seen = 0;
        for s in drawn_like('x').filter(|c| {
            let mut ops = Vec::new();
            plan_char(*c, &mut ops);
            ops == [Op::End]
        }) {
            for z in confusables::ZEROS {
                let d = char::from_u32(*z as u32 + 6).unwrap();
                if std::iter::once(d).nfkd().ne([d]) {
                    // The first reading has it as its value.
                    continue;
                }
                let text = format!("{s}2garden3{d}");
                let first: Vec<u32> = toks(&text)
                    .iter()
                    .filter(|t| t.hash == term_hash("garden"))
                    .map(|t| t.pos)
                    .collect();
                if first == [1] {
                    assert!(reads(&text, "garden", 2), "{text}");
                    seen += 1;
                }
            }
        }
        assert!(seen > 10, "{seen}");
    }

    /// A word that starts with an s is read as any other: only a season and
    /// episode isn't.
    #[test]
    fn a_word_that_starts_with_s_has_its_forms() {
        for word in ["silver", "sister", "stone"] {
            for text in digits_for_letters(word).filter(|t| t.starts_with('s')) {
                let mut out = Vec::new();
                all_tokens(&text, &mut out);
                assert!(out.iter().any(|t| t.hash == term_hash(word)), "{text}");
            }
        }
        for text in ["sl1ver5", "s1lver5", "s1l5"] {
            assert_ne!(extras(text), [], "{text}");
        }
    }

    /// A word too long to keep stops being read in other ways once they
    /// cost more than what's left of the budget, and is cut there.
    #[test]
    fn a_long_words_forms_stop_at_the_budget() {
        let word = format!("1{}1", "x".repeat(10_000));
        let read = |limit: u64| {
            let mut tok = Tokenizer::default();
            tok.meter(limit);
            tok.text(&word, &mut Vec::new());
            (tok.work, tok.over(), tok.long.formed as usize)
        };
        let (work, over, formed) = read(crate::core::BUDGET);
        assert!(!over && formed > 7 * word.len(), "{formed}");
        let whole = formed as u64 * cost::FORMED_BYTE;
        for forms in 0..7 {
            // Half of one more, which leaves room for what comes after them.
            let left = forms * word.len() + word.len() / 2;
            let (_, over, formed) = read(work - whole + left as u64 * cost::FORMED_BYTE);
            assert!(over);
            assert!(
                (left..left + word.len()).contains(&formed),
                "{forms}: {formed}"
            );
        }
        assert!(!read(work).1 && read(work - 1).1);
    }

    /// Numbers, resolutions, codecs and episodes get no extra readings,
    /// nor does text in a script that only partly looks like ASCII.
    #[test]
    fn ordinary_words_have_no_extra_readings() {
        for text in [
            "2019",
            "1080p",
            "720p",
            "x264",
            "h265",
            "S01E02",
            "s1e10",
            "5.1",
            "garden",
            "Год",
            "Привет Мир",
            "第一話 東京",
            "مرحبا",
        ] {
            assert_eq!(extras(text), [], "{text}");
        }
    }

    /// A word gets at most [`MAX_FORMS`] forms, however many it could.
    #[test]
    fn extra_forms_are_capped() {
        let n = |text: &str| extras(text).len();
        assert!(n("a1b1c") < MAX_FORMS);
        assert_eq!(n("ga1b1c2da1b1c2ea1b1c2fa1b1c"), MAX_FORMS);
        assert_eq!(n(&"ga1b1c2".repeat(200)), MAX_FORMS);
    }

    #[test]
    fn numbers_stay_numbers() {
        // An all-digit word isn't re-read as letters.
        let t = toks("15 1080");
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].num(), Some(15));
    }

    #[test]
    fn paths_continue_positions() {
        let mut out = Vec::new();
        Tokenizer::default().path(&["one two", "three.mkv"], &mut out);
        assert!(
            out.iter()
                .any(|t| t.hash == term_hash("three") && t.pos == 2)
        );
        // A segment boundary ends a word.
        Tokenizer::default().path(&["ab", "cd"], &mut out);
        assert!(!out.iter().any(|t| t.hash == term_hash("abcd")));
    }

    /// Decomposing a text reorders only runs of characters with a
    /// combining class, so reading a text a character at a time
    /// ([`plan_char`]) gives what decomposing it whole does, as long as
    /// every such character is dropped: a combining mark.
    #[test]
    fn every_reordered_character_is_a_combining_mark() {
        use unicode_normalization::char::canonical_combining_class;
        for c in (0..=0x10FFFF).filter_map(char::from_u32) {
            if canonical_combining_class(c) != 0 {
                assert!(is_combining_mark(c), "U+{:04X}", c as u32);
            }
        }
    }

    #[test]
    fn bounded() {
        // Four tokens a word: past the cap, cut at it.
        let long = "a1 ".repeat(MAX_TOKENS / 2);
        assert_eq!(toks(&long).len(), MAX_TOKENS);
        let huge = "x".repeat(100_000);
        assert_eq!(toks(&huge).len(), 1);
    }

    /// Every character the joined reading ignores ([`ignored`]).
    fn all_ignored() -> Vec<char> {
        (0..=0x10FFFF)
            .filter_map(char::from_u32)
            .filter(|&c| ignored(c))
            .collect()
    }

    /// The format characters that show and the line and paragraph
    /// separators, at the ends of each range: word breaks in the earlier
    /// reading, nothing in the joined one.
    const VISIBLE: [char; 15] = [
        '\u{0600}',
        '\u{0605}',
        '\u{06DD}',
        '\u{070F}',
        '\u{0890}',
        '\u{0891}',
        '\u{08E2}',
        '\u{110BD}',
        '\u{110CD}',
        '\u{FFF9}',
        '\u{FFFB}',
        '\u{13430}',
        '\u{1343F}',
        '\u{2028}',
        '\u{2029}',
    ];

    /// `invisible` is exactly Unicode's default-ignorable characters,
    /// written out here on their own; every Cf character is either ignored
    /// or a known visible one; [`newly_ignored`] is exactly what it
    /// ignores that the matching before didn't; and [`mark`] is exactly
    /// what the joined reading ignores that the matching before didn't.
    #[test]
    fn invisible_is_exactly_the_default_ignorables() {
        let expected = |c: char| {
            matches!(
                c,
                '\u{00AD}'
                    | '\u{034F}'
                    | '\u{061C}'
                    | '\u{115F}'..='\u{1160}'
                    | '\u{17B4}'..='\u{17B5}'
                    | '\u{180B}'..='\u{180F}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{206F}'
                    | '\u{3164}'
                    | '\u{FE00}'..='\u{FE0F}'
                    | '\u{FEFF}'
                    | '\u{FFA0}'
                    | '\u{FFF0}'..='\u{FFF8}'
                    | '\u{1BCA0}'..='\u{1BCA3}'
                    | '\u{1D173}'..='\u{1D17A}'
                    | '\u{E0000}'..='\u{E0FFF}'
            )
        };
        // What the matching before ignored, verbatim.
        let before = |c: char| {
            matches!(
                c,
                '\u{00AD}'
                    | '\u{034F}'
                    | '\u{061C}'
                    | '\u{115F}'
                    | '\u{1160}'
                    | '\u{17B4}'
                    | '\u{17B5}'
                    | '\u{180E}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{2064}'
                    | '\u{2066}'..='\u{206F}'
                    | '\u{3164}'
                    | '\u{FE00}'..='\u{FE0F}'
                    | '\u{FEFF}'
                    | '\u{FFA0}'
            )
        };
        for c in (0..=0x10FFFF).filter_map(char::from_u32) {
            let at = c as u32;
            assert_eq!(invisible(c), expected(c), "U+{at:04X}");
            // The splitting reader breaks words exactly where the
            // matching before did.
            if !is_combining_mark(c) {
                let newly = invisible(c) && !before(c);
                assert_eq!(newly_ignored(c), newly, "U+{at:04X}");
                assert_eq!(mark(c), ignored(c) && !before(c), "U+{at:04X}");
            }
            if lodestar_metainfo::format_char(c) {
                assert!(invisible(c) || visible_mark(c), "U+{at:04X} is Cf");
            }
            let visible = matches!(
                c,
                '\u{0600}'..='\u{0605}'
                    | '\u{06DD}'
                    | '\u{070F}'
                    | '\u{0890}'..='\u{0891}'
                    | '\u{08E2}'
                    | '\u{110BD}'
                    | '\u{110CD}'
                    | '\u{FFF9}'..='\u{FFFB}'
                    | '\u{13430}'..='\u{1343F}'
                    | '\u{2028}'..='\u{2029}'
            );
            assert_eq!(visible_mark(c), visible, "U+{at:04X}");
            assert!(!(visible && invisible(c)), "U+{at:04X}");
        }
        let hello = toks("hello");
        for c in all_ignored() {
            assert_eq!(toks(&format!("hel{c}lo")), hello, "U+{:04X}", c as u32);
        }
    }

    /// The Mongolian free variation selectors (U+180B–180D, U+180F) are
    /// default-ignorable and combining marks: dropped in both readings, as
    /// the matching before dropped them, so they join a word, never split
    /// one, and ask for no second reading
    /// (docs/decisions/2026-11-21-X-filter-dicp-doc.md).
    #[test]
    fn mongolian_free_variation_selectors_read_as_nothing() {
        let alpha_beta = crate::rules::keyword_tokens("alpha beta");
        for c in ['\u{180B}', '\u{180C}', '\u{180D}', '\u{180F}'] {
            let at = c as u32;
            assert!(is_combining_mark(c), "U+{at:04X} is a combining mark");
            assert!(invisible(c), "U+{at:04X}");
            assert!(!newly_ignored(c) && !mark(c), "U+{at:04X}");
            let mut ops = Vec::new();
            plan_char(c, &mut ops);
            assert!(ops.is_empty(), "U+{at:04X} reads as nothing: {ops:?}");
            assert_eq!(toks(&format!("hel{c}lo")), toks("hello"), "U+{at:04X}");
            assert!(has(&format!("hel{c}lo"), "hello", 0), "U+{at:04X}");
            assert!(!has(&format!("hel{c}lo"), "hel", 0), "U+{at:04X}");
            assert!(has(&format!("alpha{c}beta"), "alphabeta", 0), "U+{at:04X}");
            let mut t = Vec::new();
            tokens(&format!("The.Al{c}pha.{c}Be{c}ta{c}.2019"), &mut t);
            assert!(crate::rules::in_a_row(&alpha_beta, &t), "U+{at:04X}");
            assert!(!splits([format!("na\u{0430}me{c}").as_str()]), "U+{at:04X}");
        }
        // U+180E, the vowel separator, is a format character, ignored as
        // it was.
        assert!(invisible('\u{180E}') && !is_combining_mark('\u{180E}'));
    }

    /// Golden cases: the ranges `invisible` didn't cover before join a
    /// word (docs/decisions/2026-11-02-F-normalize-invisible.md).
    #[test]
    fn newly_ignored_ranges_join_a_word() {
        let alpha_beta = crate::rules::keyword_tokens("alpha beta");
        for c in [
            '\u{2065}',
            '\u{FFF0}',
            '\u{FFF8}',
            '\u{1BCA0}',
            '\u{1BCA3}',
            '\u{1D173}',
            '\u{1D17A}',
            '\u{E0000}',
            '\u{E0001}',
            '\u{E0002}',
            '\u{E0020}',
            '\u{E007F}',
            '\u{E0080}',
            '\u{E00FF}',
            '\u{E01F0}',
            '\u{E0FFF}',
        ] {
            let at = c as u32;
            assert!(has(&format!("hel{c}lo"), "hello", 0), "U+{at:04X}");
            assert!(!has(&format!("hel{c}lo"), "hel", 0), "U+{at:04X}");
            let mut t = Vec::new();
            tokens(&format!("The.Al{c}pha.{c}Be{c}ta{c}.2019"), &mut t);
            assert!(crate::rules::in_a_row(&alpha_beta, &t), "U+{at:04X}");
            // Between two words, as between any two letters, it reads as
            // nothing: what shows is one word.
            assert!(has(&format!("alpha{c}beta"), "alphabeta", 0), "U+{at:04X}");
        }
    }

    /// Golden cases: the format characters that show, and the line and
    /// paragraph separators, join a word in the joined reading and break
    /// it in the earlier one, as they did
    /// (docs/decisions/2026-11-02-F-visible-format-two-readings.md).
    #[test]
    fn visible_marks_read_both_ways() {
        let split = |text: &str| {
            let mut out = Vec::new();
            Tokenizer::splitting().text(text, &mut out);
            out
        };
        for c in VISIBLE {
            let at = c as u32;
            let text = format!("alpha{c}beta");
            assert!(splits([text.as_str()]), "U+{at:04X}");
            assert_eq!(toks(&text), toks("alphabeta"), "U+{at:04X}");
            assert_eq!(split(&text), toks("alpha beta"), "U+{at:04X}");
            let bad = format!("ba{c}d");
            assert_eq!(toks(&bad), toks("bad"), "U+{at:04X}");
            assert_eq!(split(&bad), toks("ba d"), "U+{at:04X}");
        }
    }

    fn read_apart(paths: &[Vec<String>]) -> (Vec<Token>, Vec<usize>, Vec<bool>) {
        let (mut out, mut ends, mut apart) = (Vec::new(), vec![0], Vec::new());
        paths_apart(
            paths.iter().map(|p| &p[..]),
            &mut Flat {
                out: &mut out,
                ends: &mut ends,
            },
            &mut apart,
        );
        (out, ends, apart)
    }

    /// A spelled-out run open at a `/` reads differently whole, and is
    /// marked so; one that ends before it isn't.
    #[test]
    fn a_run_over_a_slash_is_marked() {
        let path = |p: &str| p.split('/').map(String::from).collect::<Vec<_>>();
        let (_, _, apart) = read_apart(&[path("l/e/x/a.mkv"), path("lexa/x.mkv"), path("a.b.c/d")]);
        assert_eq!(apart, [false, true, false]);
        let mut apart_read = Vec::new();
        Tokenizer::default().path(&path("l/e/x/a.mkv"), &mut apart_read);
        let (whole, ends, _) = read_apart(&[path("l/e/x/a.mkv")]);
        assert_ne!(&whole[ends[0]..ends[1]], &apart_read[..]);
    }

    /// A segment for the reads below: words, characters each reading
    /// reads differently, single letters and other characters.
    const SEGMENT: &str =
        "([a-z0-9]{1,6}|[a-z]|\u{2028}|\u{0605}|\u{FFF9}|\u{200B}|\\PC|[ .]){0,12}";

    proptest::proptest! {
        /// The core's check before reading never counts more than the
        /// read does, so nothing within the budget is held unread.
        #[test]
        fn the_least_cost_is_never_more_than_the_read(
            name in SEGMENT,
            folders in proptest::collection::vec(proptest::collection::vec(SEGMENT, 0..4), 1..7),
            files in proptest::collection::vec((proptest::prelude::any::<proptest::sample::Index>(), SEGMENT), 0..24),
        ) {
            let paths: Vec<Vec<String>> = files
                .into_iter()
                .map(|(at, own)| {
                    let mut p = folders[at.index(folders.len())].clone();
                    if !own.is_empty() || !p.is_empty() {
                        p.push(own);
                    }
                    p
                })
                .collect();
            let least = name.len() as u64 + paths.iter().map(|p| least_path_cost(p)).sum::<u64>();
            let (mut out, mut ends, mut apart) = (Vec::new(), Vec::new(), Vec::new());
            let read = read_whole(&name, paths.iter().map(|p| &p[..]), &mut Flat { out: &mut out, ends: &mut ends }, &mut apart);
            proptest::prop_assert!(least <= read.work.unwrap(), "{} > {:?}", least, read.work);
        }

        /// The read notes a character the earlier reading reads as a word
        /// break exactly where [`splits`] finds one, and the earlier
        /// reading of every path, folders shared, is each path's own.
        #[test]
        fn the_reads_note_marks_and_read_each_path_whole(
            name in SEGMENT,
            folders in proptest::collection::vec(proptest::collection::vec(SEGMENT, 0..3), 1..6),
            files in proptest::collection::vec((proptest::prelude::any::<proptest::sample::Index>(), SEGMENT), 0..12),
        ) {
            let paths: Vec<Vec<String>> = files
                .into_iter()
                .map(|(at, own)| {
                    let mut p = folders[at.index(folders.len())].clone();
                    p.push(own);
                    p
                })
                .collect();
            let (mut out, mut ends, mut apart) = (Vec::new(), Vec::new(), Vec::new());
            let read = read_whole(&name, paths.iter().map(|p| &p[..]), &mut Flat { out: &mut out, ends: &mut ends }, &mut apart);
            let texts = std::iter::once(&name[..]).chain(paths.iter().flatten().map(|s| &s[..]));
            proptest::prop_assert_eq!(read.marks, splits(texts));
            proptest::prop_assert!(read.work.is_some());
            let (mut split, mut split_ends) = (Vec::new(), Vec::new());
            let read = read_split(&name, paths.iter().map(|p| &p[..]), &mut Flat { out: &mut split, ends: &mut split_ends });
            proptest::prop_assert!(read.work.is_some());
            let mut each = Vec::new();
            Tokenizer::splitting().text(&name, &mut each);
            proptest::prop_assert_eq!(settled(&split[..split_ends[0]]), settled(&each));
            for (i, p) in paths.iter().enumerate() {
                let mut each = Vec::new();
                Tokenizer::splitting().text(&p.join("/"), &mut each);
                proptest::prop_assert_eq!(settled(&split[split_ends[i]..split_ends[i + 1]]), settled(&each), "{:?}", p);
            }
        }
    }

    proptest::proptest! {
        /// Inserting any character the joined reading ignores, anywhere in a
        /// text, never changes its tokens, so never whether a term rule
        /// that reads them matches (a core or pack term, a keyword, the
        /// core's windows).
        #[test]
        fn an_invisible_character_never_changes_a_match(
            text in "([a-e]|[a-e]{3,6}|[0-9]{1,3}|[@$]|é|ｂ|\u{0435}|e\u{301}|[ ./_-]){0,12}",
            rule in "[a-e]{1,6}( [a-e]{1,6}){0,2}",
            inserts in proptest::collection::vec((proptest::sample::select(all_ignored()), 0usize..64), 1..4),
        ) {
            let mut spliced: Vec<char> = text.chars().collect();
            for (c, at) in &inserts {
                spliced.insert(at % (spliced.len() + 1), *c);
            }
            let spliced: String = spliced.into_iter().collect();
            let (plain, hidden) = (toks(&text), toks(&spliced));
            proptest::prop_assert_eq!(&plain, &hidden);
            let words = crate::rules::keyword_tokens(&rule);
            proptest::prop_assert_eq!(
                crate::rules::in_a_row(&words, &plain),
                crate::rules::in_a_row(&words, &hidden)
            );
        }

        /// The splitting reader gives exactly the tokens of the text with
        /// each mark a space: the matching before.
        #[test]
        fn the_splitting_reader_reads_as_before(
            text in proptest::collection::vec(prop_oneof![4 => "([a-e]|[a-e]{3,6}|[0-9]{1,3}|[@$]|é|ｂ|e\u{301}|[ ./_-]|\u{200B}|\u{2065}|\u{FFF0}|\u{1BCA0}|\u{1D173}|\u{E0001}|\u{E0041}|\u{E0FFF}|\u{0600}|\u{0605}|\u{08E2}|\u{110BD}|\u{FFF9}|\u{13430}|\u{2028}|\u{2029})", 1 => listed()], 0..16),
        ) {
            let text = text.concat();
            let mut split = Vec::new();
            Tokenizer::splitting().text(&text, &mut split);
            let spaced: String = text
                .chars()
                .map(|c| if mark(c) { ' ' } else { c })
                .collect();
            let mut whole = Vec::new();
            Tokenizer::default().text(&spaced, &mut whole);
            proptest::prop_assert_eq!(settled(&split), settled(&whole));
            proptest::prop_assert_eq!(splits([text.as_str()]), text != spaced);
        }

        /// Text reads the same whether or not another word in it isn't
        /// ASCII, which reads it step by step.
        #[test]
        fn ascii_text_reads_the_same_step_by_step(
            text in "([a-cA-C0-9]|[aegdyrsAEGDYRS0-9]|[@$]|[a-c]{3,5}|x264|[ ./-]|[ ./-]|[ ./-]){0,24}",
        ) {
            // The word after stands alone, so it changes nothing before it.
            let (mut plain, mut step) = (Vec::new(), Vec::new());
            Tokenizer::default().text(&format!("{text} / plain"), &mut plain);
            Tokenizer::default().text(&format!("{text} / жжжжж"), &mut step);
            let (plain, step) = (settled(&plain), settled(&step));
            let without = |t: &[Token], w: &str| -> Vec<Token> {
                t.iter().filter(|t| t.hash != term_hash(w)).copied().collect()
            };
            proptest::prop_assert_eq!(without(&plain, "plain"), without(&step, "жжжжж"));
        }

        /// Wherever a path is marked, its segments read apart give the
        /// tokens of its joined text: letters on both sides of a `/`,
        /// look-alikes, combining marks, folders shared and forgotten.
        #[test]
        fn marked_paths_read_the_same_apart(
            segs in proptest::collection::vec(
                proptest::collection::vec((prop_oneof![4 => "([a-c]|[a-c]{4}|1|ⓐ|Ａ|e\u{301}|[@$]|x264)", 1 => listed()], "[ ./-]?"), 1..5),
                1..6,
            ),
            layout in proptest::collection::vec((0usize..6, 0usize..6, 0usize..4), 0..14),
        ) {
            let segs: Vec<String> = segs
                .iter()
                .map(|s| s.iter().map(|(w, gap)| format!("{w}{gap}")).collect())
                .collect();
            let paths: Vec<Vec<String>> = layout
                .iter()
                .map(|&(a, b, depth)| {
                    let mut p: Vec<String> = (0..depth).map(|d| segs[(a + d) % segs.len()].clone()).collect();
                    p.push(segs[b % segs.len()].clone());
                    p
                })
                .collect();
            let (whole, ends, apart) = read_apart(&paths);
            proptest::prop_assert_eq!(apart.len(), paths.len());
            for (i, p) in paths.iter().enumerate() {
                let mut alone = Vec::new();
                Tokenizer::default().path(p, &mut alone);
                if apart[i] {
                    proptest::prop_assert_eq!(settled(&whole[ends[i]..ends[i + 1]]), settled(&alone), "{:?}", p);
                }
            }
        }
    }
}
