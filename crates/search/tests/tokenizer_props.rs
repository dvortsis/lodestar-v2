//! Tokenizer invariants on arbitrary input (the fuzz target checks the same
//! on raw bytes).

use lodestar_search::tokenizer::{MAX_TOKEN_BYTES, TokKind, tokenize, tokenize_into};
use proptest::prelude::*;
use unicode_normalization::UnicodeNormalization;

/// Each token's text and position: what a query matches on.
fn terms(text: &str) -> Vec<(String, usize)> {
    tokenize(text)
        .into_iter()
        .map(|t| (t.text, t.position))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn bounded_and_well_formed(text in "\\PC{0,80}|[A-Za-z0-9 ._+\\-\\[\\]()]{0,80}|[千と尋の한국어a-z0-9.]{0,40}") {
        let mut out = Vec::new();
        tokenize_into(&text, 0, &mut out, 64);
        prop_assert!(out.len() <= 64);
        let mut last_part = None;
        for t in &out {
            prop_assert!(!t.text.is_empty() && t.text.len() <= MAX_TOKEN_BYTES);
            prop_assert!(text.is_char_boundary(t.from) && text.is_char_boundary(t.to) && t.from < t.to);
            if t.kind == TokKind::Part {
                // Parts advance one position at a time, in order.
                if let Some(p) = last_part {
                    prop_assert!(t.position > p);
                }
                last_part = Some(t.position);
            }
        }
    }

    /// A whole word, typed in any case, is always a token of the name:
    /// either its only part or the compound of its parts.
    #[test]
    fn whole_words_are_findable(word in "[A-Za-z0-9]{1,24}") {
        let all: Vec<String> = tokenize(&word).into_iter().map(|t| t.text).collect();
        let lower = word.to_lowercase();
        prop_assert!(all.contains(&lower), "{lower} not in {all:?}");
        let typed: Vec<String> = tokenize(&lower).into_iter().map(|t| t.text).collect();
        prop_assert!(typed.contains(&lower));
    }

    /// SEARCH-04: a name stored decomposed (kana with voiced marks,
    /// Hangul as jamo, Latin with combining accents) gives the terms of
    /// its composed form.
    #[test]
    fn decomposed_names_give_the_composed_terms(
        text in "[ガギグゲゴザジズゼゾダヂヅデドバビブベボパピプペポがぎぐげござじずぜぞだぢづでどばびぶべぼアイウカキクサシスタチツハヒフホンあいうかきくはひふ한국어드라마영화가나다라ÀÉÎÕÜàéîõüçñ a-z0-9.\\-]{0,40}"
    ) {
        let nfd: String = text.nfd().collect();
        prop_assert_eq!(terms(&nfd), terms(&text));
    }

    /// Half-width katakana, voiced marks included, gives the terms of the
    /// full-width text.
    #[test]
    fn half_width_kana_gives_the_full_width_terms(text in "[ｦ-ﾟ a-z0-9.]{0,40}") {
        let full: String = text.nfkc().collect();
        prop_assert_eq!(terms(&text), terms(&full));
    }
}
