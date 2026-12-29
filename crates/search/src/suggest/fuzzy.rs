//! A Levenshtein automaton over bytes, for "did you mean" terms from the
//! term dictionaries (§8). Words reach it folded to ASCII, where bytes
//! are characters. A term may still have letters of two bytes or more:
//! two edits or more here, one where terms are ranked
//! ([`crate::query::edit_distance`]). [`Lev::by_letter`] takes those of
//! two bytes as one.
//!
//! The walk of a dictionary takes a step per byte it reads, a few hundred
//! thousand for a misspelt word at 10M torrents, so a state is a few bits
//! on the stack: for each number of edits, the prefixes of the word that
//! the bytes read so far can be turned into with that many at most. One
//! step moves them all at once (Wu and Manber's bit-parallel matching).

use std::cell::Cell;

use tantivy_fst::Automaton;

use crate::cancel::CancelToken;
use crate::tokenizer::MAX_TOKEN_BYTES;

const _: () = assert!(MAX_TOKEN_BYTES <= 64);

/// Bytes stepped between two looks at the token.
const CHECK_EVERY: u32 = 1024;

/// The most edits it looks for ([`allowed`]).
pub(crate) const MAX_EDITS: u8 = 2;

/// No edits, one, and so on up to [`MAX_EDITS`].
const LEVELS: usize = MAX_EDITS as usize + 1;

/// Matches terms within `distance` edits of `word`. With a token, the walk
/// over the term dictionary stops once it stops: from the first look that
/// finds it stopped, no state matches or continues, so the stream ends and
/// its caller checks the token.
#[derive(Debug, Clone)]
pub(crate) struct Lev<'a> {
    /// For each byte, the places of the word that hold it.
    at: Box<[u64; 256]>,
    /// The bits of the word's prefixes, and of the whole word.
    prefixes: u64,
    whole: u64,
    distance: usize,
    /// [`Lev::by_letter`].
    by_letter: bool,
    cancel: Option<&'a CancelToken>,
    steps: Cell<u32>,
    /// Set by the first look that finds the token stopped; it stays set.
    halted: Cell<bool>,
}

/// Where a walk stands ([`Lev`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Near {
    /// Bit `i` of the `k`-th: the word's first `i + 1` bytes are within
    /// `k` edits of the bytes read.
    within: [u64; LEVELS],
    /// The bytes read, up to [`LEVELS`]: the empty prefix is that many
    /// edits away.
    read: u8,
}

/// No continuation can come within the distance.
const DEAD: Near = Near {
    within: [0; LEVELS],
    read: LEVELS as u8,
};

impl Near {
    /// 1 when the empty prefix is within `k` edits.
    fn empty(&self, k: usize) -> u64 {
        u64::from(usize::from(self.read) <= k)
    }
}

impl<'a> Lev<'a> {
    /// `word` is a token, so its prefixes fit the bits
    /// ([`MAX_TOKEN_BYTES`]), and `distance` at most [`MAX_EDITS`].
    pub(crate) fn new(word: &str, distance: u8) -> Lev<'a> {
        let distance = usize::from(distance);
        assert!(word.len() <= MAX_TOKEN_BYTES && distance < LEVELS);
        let mut at = Box::new([0; 256]);
        for (i, b) in word.bytes().enumerate() {
            at[usize::from(b)] |= 1 << i;
        }
        let whole = 1u64.unbounded_shl(word.len() as u32).wrapping_sub(1);
        Lev {
            at,
            prefixes: whole,
            whole: whole ^ (whole >> 1),
            distance,
            by_letter: false,
            cancel: None,
            steps: Cell::new(0),
            halted: Cell::new(false),
        }
    }

    /// The same for an ASCII word, with a term's letter of two bytes one
    /// edit instead of two. A term with a longer letter doesn't match. So
    /// at one edit it matches the terms one letter away that a walk of
    /// two edits, byte for byte, would reach.
    pub(crate) fn by_letter(self) -> Lev<'a> {
        assert!(self.at[0x80..].iter().all(|&b| b == 0));
        Lev {
            by_letter: true,
            ..self
        }
    }

    /// The same, stopping once `cancel` does.
    pub(crate) fn until(self, cancel: &'a CancelToken) -> Lev<'a> {
        Lev {
            cancel: Some(cancel),
            ..self
        }
    }

    /// Whether the walk is halted: the token is looked at every
    /// [`CHECK_EVERY`] steps, and once it's found stopped every later step
    /// is halted too.
    fn stopped(&self) -> bool {
        if self.halted.get() {
            return true;
        }
        let n = self.steps.get().wrapping_add(1);
        self.steps.set(n);
        let halt =
            n.is_multiple_of(CHECK_EVERY) && self.cancel.is_some_and(CancelToken::is_stopped);
        self.halted.set(halt);
        halt
    }

    fn alive(&self, s: &Near) -> bool {
        s.within[self.distance] | s.empty(self.distance) != 0
    }
}

impl Automaton for Lev<'_> {
    type State = Near;

    fn start(&self) -> Near {
        // With nothing read, `k` edits give the first `k` bytes.
        Near {
            within: std::array::from_fn(|k| ((1 << k) - 1) & self.prefixes),
            read: 0,
        }
    }

    fn is_match(&self, s: &Near) -> bool {
        // The empty word has no bit: it's its own empty prefix.
        !self.halted.get()
            && (s.within[self.distance] & self.whole != 0
                || self.whole == 0 && s.empty(self.distance) != 0)
    }

    fn can_match(&self, s: &Near) -> bool {
        !self.halted.get() && self.alive(s)
    }

    fn accept(&self, s: &Near, byte: u8) -> Near {
        if !self.alive(s) || self.stopped() {
            return DEAD;
        }
        if self.by_letter {
            match byte {
                // The rest of a letter: its first byte was the edit.
                0x80..=0xbf => return *s,
                // The first of three bytes or four.
                0xe0.. => return DEAD,
                _ => {}
            }
        }
        let here = self.at[usize::from(byte)];
        // Each prefix one byte longer, the empty one included.
        let longer = |s: &Near, k: usize| (s.within[k] << 1) | s.empty(k);
        let mut next = Near {
            within: [0; LEVELS],
            read: (s.read + 1).min(LEVELS as u8),
        };
        next.within[0] = longer(s, 0) & here;
        for k in 1..=self.distance {
            // The byte is the word's next one; or an edit: a byte more
            // than the word has, another in its place, or the word's next
            // one left out.
            next.within[k] =
                ((longer(s, k) & here) | s.within[k - 1] | longer(s, k - 1) | longer(&next, k - 1))
                    & self.prefixes;
        }
        next
    }
}

/// The edits allowed for a word of `len` letters, as for `~fuzzy` terms
/// (§8): 1 under 6 letters, else 2; none under 3.
pub(crate) fn allowed(len: usize) -> Option<u8> {
    match len {
        0..3 => None,
        3..6 => Some(1),
        _ => Some(2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::edit_distance;

    fn matches(word: &str, d: u8, term: &str) -> bool {
        let a = Lev::new(word, d);
        let mut s = a.start();
        for b in term.bytes() {
            s = a.accept(&s, b);
        }
        a.is_match(&s)
    }

    #[test]
    fn agrees_with_edit_distance() {
        let words = ["knight", "dark", "matrix", "abc", "a", ""];
        let terms = [
            "knigth", "night", "knights", "dart", "drak", "matrx", "mtrix", "abd", "xyz", "", "a",
            "kn",
        ];
        for w in words {
            for t in terms {
                for d in 0..=2u8 {
                    assert_eq!(
                        matches(w, d, t),
                        edit_distance(w, t) <= usize::from(d),
                        "{w} {t} {d}"
                    );
                }
            }
        }
    }

    /// By letter, one edit matches what is one letter away and two bytes
    /// at most.
    #[test]
    fn by_letter_a_letter_of_two_bytes_is_one_edit() {
        let bytes = |s: &str| s.bytes().map(char::from).collect::<String>();
        let terms = [
            "knight",
            "knights",
            "knightт",
            "knighт",
            "тnight",
            "ħknight",
            "knħight",
            "knħght",
            "knihgт",
            "knтghт",
            "knightтт",
            "knightა",
            "knighა",
            "kn𐐨ght",
            "knigт",
            "т",
            "",
        ];
        for word in ["knight", "k", ""] {
            let a = Lev::new(word, 1).by_letter();
            for term in terms {
                let mut s = a.start();
                let mut reached = true;
                for b in term.bytes() {
                    reached &= a.can_match(&s);
                    s = a.accept(&s, b);
                }
                let near = edit_distance(word, term) <= 1
                    && edit_distance(&bytes(word), &bytes(term)) <= 2;
                assert_eq!(a.is_match(&s), near, "{word} {term}");
                assert!(reached || !near, "{word} {term}");
            }
        }
    }

    /// A stopped token halts the walk at its first look, and every step
    /// after it is dead; a live one changes nothing.
    #[test]
    fn a_stopped_token_ends_the_walk() {
        let live = CancelToken::new();
        let a = Lev::new("knight", 2).until(&live);
        for _ in 0..3 * CHECK_EVERY {
            assert!(a.can_match(&a.accept(&a.start(), b'k')));
        }
        let stopped = CancelToken::new();
        stopped.cancel();
        let a = Lev::new("knight", 2).until(&stopped);
        for _ in 1..CHECK_EVERY {
            assert!(a.can_match(&a.accept(&a.start(), b'k')));
        }
        // The first look: halted, and so is every state after it, fresh
        // or already on the walk's stack.
        let before = a.start();
        assert!(!a.can_match(&a.accept(&a.start(), b'k')));
        for b in *b"knx" {
            let s = a.accept(&a.start(), b);
            assert!(!a.can_match(&s) && !a.is_match(&s));
        }
        assert!(!a.can_match(&before), "a state from before the stop");
    }

    proptest::proptest! {
        /// Every word and term, up to a token's length, against the
        /// edit distance itself, and no state is dead while some end of
        /// the term could still come within the distance.
        #[test]
        fn agrees_with_edit_distance_on_any_word(
            word in "[abc]{0,8}|[a-e]{62,64}",
            edits in proptest::collection::vec((0usize..64, 0u8..3, proptest::char::range('a', 'e')), 0..4),
            d in 0u8..=2,
        ) {
            // Near the word, or nothing would ever match.
            let mut term: Vec<char> = word.chars().collect();
            for (at, how, c) in edits {
                let at = at.min(term.len());
                match how {
                    0 => term.insert(at, c),
                    1 if at < term.len() => term[at] = c,
                    _ if at < term.len() => { term.remove(at); }
                    _ => {}
                }
            }
            let term: String = term.into_iter().collect();
            let near = edit_distance(&word, &term) <= usize::from(d);
            proptest::prop_assert_eq!(matches(&word, d, &term), near);
            let a = Lev::new(&word, d);
            let mut s = a.start();
            for b in term.bytes() {
                proptest::prop_assert!(a.can_match(&s) || !near);
                s = a.accept(&s, b);
            }
        }
    }

    /// Over a real term dictionary: a live walk yields every term; a
    /// stopped one yields nothing once it's halted.
    #[test]
    fn a_stopped_walk_over_a_dictionary_yields_nothing_more() {
        use tantivy_fst::{IntoStreamer, Map, Streamer};
        let terms: Vec<[u8; 2]> = (0..20_000u16).map(u16::to_be_bytes).collect();
        let map = Map::from_iter(terms.iter().map(|t| (t, 0u64))).unwrap();
        // Distance 2 matches every 2-byte term, so the walk visits them all.
        let count = |a: &Lev<'_>| {
            let mut s = map.search(a).into_stream();
            let mut n = 0usize;
            while s.next().is_some() {
                n += 1;
            }
            n
        };
        let live = CancelToken::new();
        assert_eq!(count(&Lev::new("00", 2).until(&live)), terms.len());
        let stopped = CancelToken::new();
        stopped.cancel();
        let a = Lev::new("00", 2).until(&stopped);
        let yielded = count(&a);
        // Each term costs at least one step, so only terms reached before
        // the first look yield; after it, the walk yields nothing.
        assert!(a.halted.get());
        assert!(yielded < CHECK_EVERY as usize, "{yielded} terms");
    }

    #[test]
    fn edits_by_length() {
        assert_eq!(allowed(2), None);
        assert_eq!(allowed(3), Some(1));
        assert_eq!(allowed(5), Some(1));
        assert_eq!(allowed(6), Some(2));
    }
}
