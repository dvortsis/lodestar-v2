//! Lines the code didn't type: the third-party crates' (Libraries, capped
//! at warnings by default) and the first-party ones the follow-up sweep
//! converts. They pass the reloadable filter, which holds each
//! component's level, and are scrubbed before any output sees them: URLs
//! lose their queries, userinfo and passkey-like segments, and runs that
//! look like an info hash or a session secret are hidden.

use std::fmt;

use lodestar_log::Component;
use lodestar_log::url::scrub_text;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

use super::entry::MAX_ENTRY;
use super::format::Untyped;

/// Hands every `tracing` event to the runtime.
#[derive(Debug, Clone, Copy, Default)]
pub struct Forward;

#[derive(Default)]
struct Fields {
    message: String,
    fields: Vec<(String, String)>,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "message" => self.message = value.to_string(),
            name => self.fields.push((name.to_string(), value.to_string())),
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        match field.name() {
            "message" => self.message = format!("{value:?}"),
            name => self.fields.push((name.to_string(), format!("{value:?}"))),
        }
    }
}

/// `event` as an untyped line, scrubbed. The message and each value are
/// cut to [`MAX_ENTRY`] before they're scrubbed ([`scrub_cut`]), so a long
/// one costs no more to scrub than one that size.
pub fn untyped(event: &Event<'_>) -> Untyped {
    let meta = event.metadata();
    let mut f = Fields::default();
    event.record(&mut f);
    let target = meta.target();
    let mut truncated = false;
    let mut scrub = |text: &str| {
        let (shown, cut) = scrub_cut(text);
        truncated |= cut;
        shown
    };
    let message = scrub(&f.message);
    let fields = f.fields.into_iter().map(|(k, v)| (k, scrub(&v))).collect();
    Untyped {
        level: super::level_of(meta.level()),
        target: target.to_string(),
        component: super::component_of(target)
            .unwrap_or(Component::Libraries)
            .name(),
        message,
        fields,
        truncated,
    }
}

/// `text` scrubbed, and whether it was cut. One longer than [`MAX_ENTRY`]
/// is cut first: at a character boundary, then back to the last place a
/// value can end (whitespace, a quote, `,`, `&` or `;`), so a value the
/// cut falls in goes whole and no part of it is left to scrub on its own.
/// With no such place, only the marker `…` is left. A URL whose
/// authority is still open at the cut goes whole too. What's kept is
/// scrubbed and ends in `…`.
pub fn scrub_cut(text: &str) -> (String, bool) {
    if text.len() <= MAX_ENTRY {
        return (scrub_text(text), false);
    }
    let mut end = MAX_ENTRY;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let kept = text[..end]
        .char_indices()
        .rev()
        .find(|&(_, c)| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '&' | ';'))
        .map_or("", |(at, c)| &text[..at + c.len_utf8()]);
    // A URL whose authority the cut leaves open may have its userinfo
    // run on past the boundary to an `@` after the cut: it goes whole.
    let kept = match kept.rfind("://") {
        Some(at) if !kept[at + 3..].contains(['@', '/', '?', '#']) => {
            let scheme = kept[..at]
                .char_indices()
                .rev()
                .find(|&(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
                .map_or(0, |(i, c)| i + c.len_utf8());
            &kept[..scheme]
        }
        _ => kept,
    };
    (format!("{}…", scrub_text(kept)), true)
}

impl<S: Subscriber> Layer<S> for Forward {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        if let Some(rt) = super::runtime() {
            rt.record_untyped(&untyped(event));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The words (runs of letters, digits and `_`) in `s`.
    fn words(s: &str) -> std::collections::HashSet<&str> {
        s.split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty())
            .collect()
    }

    /// A run with no place a value can end in it, `len` bytes or a little
    /// more: a token, a dotted run like a web token, a URL with userinfo
    /// and a query, or hash-like hex runs. Or a URL whose userinfo, a
    /// token, holds such places, and ends past them.
    fn run(form: u8, len: usize, seed: u64) -> String {
        let mut s = match form {
            0 => String::from("ZqTok9"),
            1 => String::from("eyJZq9.eyJ"),
            2 => String::from("https://zquser:ZqPw9@zq.example/p?zqk=ZqV9"),
            4 => String::from("https://ghp_Zq9"),
            _ => String::new(),
        };
        let mut x = seed | 1;
        while s.len() < len {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            if form == 3 {
                // A hash's 40 hex digits, then another, joined by `-`.
                s.push(char::from(b"0123456789abcdef"[(x % 16) as usize]));
                if s.len() % 41 == 40 {
                    s.push('-');
                }
                continue;
            }
            let c = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_."
                [(x % 65) as usize];
            s.push(char::from(c));
            if form == 2 && s.len() % 97 == 0 {
                s.push_str("&zq=ZqV9");
            }
            if form == 4 && s.len() % 53 == 0 {
                s.push([',', '\'', '"', ' ', ';', '&'][(x % 6) as usize]);
            }
        }
        if form == 4 {
            s.push_str("@zq.example/p");
        }
        s
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// A line cut before it's scrubbed shows no word the whole line,
        /// scrubbed, doesn't show (so neither a word it hides nor a piece
        /// of one), wherever the cut falls in a run with no place a value
        /// can end in it.
        #[test]
        fn a_cut_line_shows_nothing_the_whole_line_hides(
            before in proptest::sample::select(vec![
                "", "token=", "password: \"", "Bearer ", "x ", "url=", "api_key='", "&k=",
            ]),
            form in 0u8..5,
            // Where the run starts, before the cut.
            start in 0usize..MAX_ENTRY,
            extra in 1usize..(20 << 10),
            seed in any::<u64>(),
            after in proptest::sample::select(vec!["", " ok", "\" ok", "&x=1"]),
        ) {
            let filler = "w ".repeat(start / 2);
            let line = format!("{filler}{before}{}{after}", run(form, MAX_ENTRY - start + extra, seed));
            let (cut, truncated) = scrub_cut(&line);
            prop_assert!(truncated && cut.len() <= MAX_ENTRY + '…'.len_utf8());
            let whole = scrub_text(&line);
            let leaked: Vec<&str> = words(&cut).difference(&words(&whole)).copied().collect();
            prop_assert!(leaked.is_empty(), "{:?}", leaked);
        }
    }

    #[test]
    fn a_short_value_is_scrubbed_whole_and_a_long_one_ends_in_the_marker() {
        let (s, cut) = scrub_cut("token=abc ok");
        assert!(!cut && s == scrub_text("token=abc ok"));
        // No place a value can end: only the marker.
        let (s, cut) = scrub_cut(&"a".repeat(MAX_ENTRY + 1));
        assert!(cut && s == "…");
        // A character the cut falls in goes with the run it's in.
        let line = format!("{} {}", "é".repeat(MAX_ENTRY / 4), "é".repeat(MAX_ENTRY));
        let (s, cut) = scrub_cut(&line);
        assert!(cut && s.ends_with(" …") && s.len() <= MAX_ENTRY + 3);
    }

    #[test]
    fn a_mebibyte_line_costs_about_what_its_cut_does() {
        // The cut 1 MiB line against a line the size it's cut to, best of
        // several runs within 10 seconds.
        let big = format!("{} token={}", "w ".repeat(1 << 19), "z".repeat(1 << 10));
        let small = big[..MAX_ENTRY].to_string();
        let started = std::time::Instant::now();
        let mut best = [std::time::Duration::MAX; 2];
        loop {
            for (text, best) in [&big, &small].into_iter().zip(&mut best) {
                let t = std::time::Instant::now();
                std::hint::black_box(scrub_cut(std::hint::black_box(text)));
                *best = (*best).min(t.elapsed());
            }
            let ratio = best[0].as_secs_f64() / best[1].as_secs_f64();
            if ratio < 4.0 {
                return;
            }
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "{:?} for 1 MiB, {:?} for its cut",
                best[0],
                best[1]
            );
        }
    }
}
