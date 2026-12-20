//! A Levenshtein automaton over bytes, for "did you mean" terms from the
//! term dictionaries (§8). Words reach it folded to ASCII, where bytes
//! are characters.

use std::cell::Cell;

use tantivy_fst::Automaton;

use crate::cancel::CancelToken;

/// Bytes stepped between two looks at the token: each step is one row of
/// the edit-distance table, so a look costs little against them.
const CHECK_EVERY: u32 = 1024;

/// Matches terms within `distance` edits of `word`. With a token, the walk
/// over the term dictionary stops once it stops: from the first look that
/// finds it stopped, no state matches or continues, so the stream ends and
/// its caller checks the token.
#[derive(Debug, Clone)]
pub(crate) struct Lev<'a> {
    word: &'a [u8],
    distance: u8,
    cancel: Option<&'a CancelToken>,
    steps: Cell<u32>,
    /// Set by the first look that finds the token stopped; it stays set.
    halted: Cell<bool>,
}

impl<'a> Lev<'a> {
    pub(crate) fn new(word: &'a str, distance: u8) -> Lev<'a> {
        Lev {
            word: word.as_bytes(),
            distance,
            cancel: None,
            steps: Cell::new(0),
            halted: Cell::new(false),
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
}

impl Automaton for Lev<'_> {
    /// The last row of the edit-distance table, or `None` once no
    /// continuation can come within the distance.
    type State = Option<Vec<u8>>;

    fn start(&self) -> Self::State {
        Some(
            (0..=self.word.len())
                .map(|i| i.min(usize::from(u8::MAX)) as u8)
                .collect(),
        )
    }

    fn is_match(&self, state: &Self::State) -> bool {
        !self.halted.get()
            && state
                .as_ref()
                .and_then(|row| row.last())
                .is_some_and(|d| *d <= self.distance)
    }

    fn can_match(&self, state: &Self::State) -> bool {
        !self.halted.get() && state.is_some()
    }

    fn accept(&self, state: &Self::State, byte: u8) -> Self::State {
        let row = state.as_ref()?;
        if self.stopped() {
            return None;
        }
        let mut next = Vec::with_capacity(row.len());
        next.push(row[0].saturating_add(1));
        for (i, c) in self.word.iter().enumerate() {
            let cost = u8::from(*c != byte);
            let d = row[i]
                .saturating_add(cost)
                .min(row[i + 1].saturating_add(1))
                .min(next[i].saturating_add(1));
            next.push(d);
        }
        next.iter()
            .min()
            .is_some_and(|d| *d <= self.distance)
            .then_some(next)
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

    /// Over a real term dictionary: a live walk yields every term; a
    /// stopped one yields nothing once it's halted.
    #[test]
    fn a_stopped_walk_over_a_dictionary_yields_nothing_more() {
        use tantivy_fst::{IntoStreamer, Map, Streamer};
        let terms: Vec<String> = (0..20_000u32).map(|i| format!("{i:06}")).collect();
        let map = Map::from_iter(terms.iter().map(|t| (t.as_str(), 0u64))).unwrap();
        // Distance 6 matches every 6-digit term, so the walk visits them all.
        let count = |a: &Lev<'_>| {
            let mut s = map.search(a).into_stream();
            let mut n = 0usize;
            while s.next().is_some() {
                n += 1;
            }
            n
        };
        let live = CancelToken::new();
        assert_eq!(count(&Lev::new("000000", 6).until(&live)), terms.len());
        let stopped = CancelToken::new();
        stopped.cancel();
        let a = Lev::new("000000", 6).until(&stopped);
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
