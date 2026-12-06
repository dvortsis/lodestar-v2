//! Lines the code didn't type: the third-party crates' (Libraries, capped
//! at warnings by default) and the first-party ones the follow-up sweep
//! converts. They pass the reloadable filter, which holds each
//! component's level, and are scrubbed before any output sees them: URLs
//! lose their queries, userinfo and passkey-like segments, and runs that
//! look like an info hash or a session secret are hidden.

use std::fmt;

use lodestar_log::Component;
use lodestar_log::url::{USERINFO_LOOKAHEAD, scrub_text, url_starts};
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
    // A URL the cut may leave open goes whole, from its scheme on: one
    // after the last hard stop runs on past the cut, and the whole-line
    // scrubber reads a userinfo up to its look-ahead past hard stops, so
    // one that starts within that look-ahead before the last hard stop may
    // end past it and run on too. Either may end in an `@` after the cut.
    let stop = kept
        .char_indices()
        .rev()
        .find(|&(_, c)| hard_stop(c))
        .map_or(0, |(at, c)| at + c.len_utf8());
    let mut from = stop.saturating_sub(USERINFO_LOOKAHEAD + 3);
    while !kept.is_char_boundary(from) {
        from += 1;
    }
    // The scheme read back as the scrubber reads it, and its separator in
    // any of the forms it reads.
    let kept = match url_starts(kept)
        .into_iter()
        .filter(|&(_, sep)| sep >= from)
        .map(|(start, _)| start)
        .min()
    {
        Some(at) => &kept[..at],
        None => kept,
    };
    // A backstop, the scrubber itself deciding where text may run on past
    // the cut: the kept text is scrubbed alone and with each of a few
    // endings that close a userinfo or a value, and only what all the
    // readings share is kept, back to a hard stop.
    let alone = scrub_text(kept);
    let mut shared = alone.len();
    for probe in PROBES {
        let with = scrub_text(&format!("{kept}{probe}"));
        let same = alone
            .char_indices()
            .zip(with.chars())
            .find(|&((_, a), b)| a != b)
            .map_or(alone.len().min(with.len()), |((at, _), _)| at);
        shared = shared.min(same);
    }
    let out = match shared == alone.len() {
        true => &alone[..],
        false => {
            let stop = alone[..shared]
                .char_indices()
                .rev()
                .find(|&(_, c)| hard_stop(c))
                .map_or(0, |(at, c)| at + c.len_utf8());
            &alone[..stop]
        }
    };
    (format!("{out}…"), true)
}

/// What closes a userinfo or a value for the scrubber, in the forms it reads:
/// what [`scrub_cut`] tries after the kept text.
const PROBES: [&str; 4] = [
    "@h.example/",
    "@h.example\\/",
    "%40h.example/",
    "x@h/a\", query: None",
];

/// What ends a userinfo for the scrubber whatever else stands there.
fn hard_stop(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '<' | '>' | '`')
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
    /// and a query, or hash-like hex runs. Or a URL whose userinfo holds
    /// such places and ends past them, in several shapes: a token, a name
    /// and digits then `/`, `?`, `#` or `@`, a name alone, a name and a
    /// password holding another `://`, or one holding line breaks, `<` and
    /// `)`.
    fn run(form: u8, len: usize, seed: u64) -> String {
        let mut s = match form {
            0 => String::from("ZqTok9"),
            1 => String::from("eyJZq9.eyJ"),
            2 => String::from("https://zquser:ZqPw9@zq.example/p?zqk=ZqV9"),
            4 => String::from("https://ghp_Zq9"),
            5 => format!(
                "https://zquser:12{}",
                ["/", "?", "#", "@"][(seed % 4) as usize]
            ),
            6 => String::from("https://zquser"),
            7 => String::from("https://zquser:Zq9a://b"),
            8 => String::from("https://zquser:Zq9\n<a)\nb\r"),
            9 => String::from("{\"url\":\"https:\\/\\/zquser:Zq9"),
            10 => String::from("GET https%3A%2F%2Fzquser%3AZq9"),
            11 => String::from("src=//zquser:Zq9"),
            12 => String::from("Url { scheme: \"https\", path: \"/zquser;Zq9;"),
            13 => String::from("x Zq9pass9key9abcdef_https://zquser:Zq9"),
            _ => String::new(),
        };
        let open = form >= 4;
        // Places a value can end, for a URL that runs on past them: often,
        // or once a few hundred bytes in.
        let every = if seed.is_multiple_of(3) { 601 } else { 53 };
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
            if open && s.len().is_multiple_of(every) {
                s.push([',', '\'', '"', ' ', ';', '&'][(x % 6) as usize]);
            }
        }
        if open {
            s.push_str(ending(form));
        }
        s
    }

    /// What closes a run of the form `form` that holds a userinfo.
    fn ending(form: u8) -> &'static str {
        match form {
            9 => "@zq.example\\/p\"}",
            10 => "%40zq.example ok",
            12 => "x@h/a\", query: None }",
            _ => "@zq.example/p",
        }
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
            form in 0u8..14,
            // Where the run starts, before the cut.
            start in 0usize..MAX_ENTRY,
            extra in 1usize..(20 << 10),
            seed in any::<u64>(),
            after in proptest::sample::select(vec!["", " ok", "\" ok", "&x=1"]),
        ) {
            let filler = "w ".repeat(start / 2);
            let line = format!("{filler}{before}{}{after}", run(form, MAX_ENTRY - start + extra, seed));
            let (cut, truncated) = scrub_cut(&line);
            // What's scrubbed is at most the limit; scrubbing may lengthen it.
            prop_assert!(truncated && cut.ends_with('…'));
            let whole = scrub_text(&line);
            let leaked: Vec<&str> = words(&cut).difference(&words(&whole)).copied().collect();
            prop_assert!(leaked.is_empty(), "{:?}", leaked);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// The same, for a run that starts shortly before the cut and ends
        /// soon after it, with places a value can end in it that don't end
        /// the run for the whole-line scrubber.
        #[test]
        fn a_line_cut_near_a_run_s_start_shows_nothing_the_whole_line_hides(
            before in proptest::sample::select(vec!["", "x ", "url=", "(", "<"]),
            form in 2u8..14,
            // How far before the cut the run starts.
            lead in 1usize..600,
            extra in 1usize..1200,
            every in 3usize..80,
            seed in any::<u64>(),
            after in proptest::sample::select(vec!["", " ok", "\" ok"]),
        ) {
            let start = MAX_ENTRY - lead;
            let filler = "w ".repeat(start / 2);
            let mut run = run(form, 0, seed);
            let mut x = seed | 1;
            while run.len() < lead + extra {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                run.push(char::from(b"abcdefghijklmnopqrstuvwxyzZq0123456789-_./:"[(x % 43) as usize]));
                if run.len().is_multiple_of(every) {
                    run.push([',', ';', '&', '\''][(x % 4) as usize]);
                    // Now and then another URL, or a magnet, after it.
                    match x % 11 {
                        0 => run.push_str("http://zq.example/a"),
                        1 => run.push_str("magnet:?xt=urn:btih:zq"),
                        _ => {}
                    }
                }
            }
            if form != 2 && form != 3 {
                run.push_str(ending(form));
            }
            let line = format!("{filler}{before}{run}{after}");
            let (cut, truncated) = scrub_cut(&line);
            prop_assert!(truncated);
            let whole = scrub_text(&line);
            let leaked: Vec<&str> = words(&cut).difference(&words(&whole)).copied().collect();
            prop_assert!(leaked.is_empty(), "{:?}", leaked);
        }
    }

    /// Each line, `|` marking where the cut falls after filler, shows no
    /// word the whole line, scrubbed, hides.
    #[test]
    fn lines_cut_in_several_shapes_show_nothing_the_whole_line_hides() {
        for shape in [
            r#"{"url":"https:\/\/zquser:Hunter2,Secret9,|More7@tracker.example\/announce"}"#,
            "GET https%3A%2F%2Fzquser%3AHunter2,Secret9,|More7@tracker.example",
            "GET https%3A%2F%2Fzquser%3AHunter2 Secret9 |More7@tracker.example",
            "GET https:%2F%2Fzquser%3AHunter2,Secret9,|More7@tracker.example",
            "GET https%3a//zquser%3AHunter2,Secret9,|More7@tracker.example",
            "src=//zquser:Hunter2,Secret9,|More7@tracker.example/a",
            r#"Url { scheme: "https", path: "/zquser;Hunter2;|x@h/a", query: None }"#,
            "x Zq9pass9key9abcdef_https://zquser:pw,|zz@h.example/p",
        ] {
            let (head, tail) = shape.split_once('|').unwrap();
            let fill = MAX_ENTRY - head.len();
            let line = format!(
                "{}{}{head}{tail}",
                "w ".repeat(fill / 2),
                " ".repeat(fill % 2)
            );
            assert_eq!(line.len() - tail.len(), MAX_ENTRY);
            let (cut, truncated) = scrub_cut(&line);
            assert!(truncated, "{shape}");
            let whole = scrub_text(&line);
            let leaked: Vec<&str> = words(&cut).difference(&words(&whole)).copied().collect();
            assert!(leaked.is_empty(), "{shape}: {leaked:?}");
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
        // The cut 1 MiB line against a line of twice the limit, also cut,
        // best of several runs within 10 seconds.
        let big = format!("{} token={}", "w ".repeat(1 << 19), "z".repeat(1 << 10));
        // A line cut too, so both are read the same way.
        let small = big[..2 * MAX_ENTRY].to_string();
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
