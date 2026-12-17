//! The 200k search benchmark against a committed baseline (X-crfix-ci-tests,
//! TEST-06).
//!
//! `search-bench --gate` holds each class to its §3 p95, which is set for
//! 10M torrents. At 200k the classes run 10 to 50 times under those
//! numbers, so a class could get several times slower and still pass. The
//! baseline catches that: `bench/search/baseline-200k.txt` holds each
//! class's p95 on CI's runners, and a class fails when its p95 is more than
//! [`TOLERANCE`] times its baseline **and** more than [`FLOOR_MS`] above it.
//!
//! - The ratio is wide because CI's shared runners vary: across 8 runs on
//!   `main`, one class's p95 spread up to 2.46× between its fastest and
//!   slowest run (the decision record has the figures).
//! - The floor keeps sub-millisecond classes, whose p95 moves by a few
//!   hundred microseconds between runs, from failing on noise.
//!
//! The file is one `<row id> <p95 in ms>` pair a line; `#` starts a comment.
//! `bench/search/baseline-from-logs.py` writes it from CI logs
//! (`bench/README.md`).

use std::collections::BTreeMap;

/// How many times its baseline a class's p95 may be (runner, §2.26).
pub const TOLERANCE: f64 = 4.0;
/// How far above its baseline a class's p95 may always be, in ms.
pub const FLOOR_MS: f64 = 1.0;

/// A parsed baseline: row id → p95 in ms.
#[derive(Debug, Clone, PartialEq)]
pub struct Baseline(pub BTreeMap<String, f64>);

impl Baseline {
    /// Parses the file's text. Every row id appears once, with a finite,
    /// positive value.
    pub fn parse(text: &str) -> Result<Baseline, String> {
        let mut rows = BTreeMap::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(id), Some(value), None) = (parts.next(), parts.next(), parts.next()) else {
                return Err(format!(
                    "line {}: expected `<row id> <p95 ms>`, found `{line}`",
                    n + 1
                ));
            };
            let value: f64 = value
                .parse()
                .map_err(|_| format!("line {}: `{value}` is not a number", n + 1))?;
            if !value.is_finite() || value <= 0.0 {
                return Err(format!("line {}: {value} is not a positive time", n + 1));
            }
            if rows.insert(id.to_owned(), value).is_some() {
                return Err(format!("line {}: {id} appears twice", n + 1));
            }
        }
        if rows.is_empty() {
            return Err("the baseline has no rows".into());
        }
        Ok(Baseline(rows))
    }
}

/// One class's p95 against its baseline.
#[derive(Debug, Clone, PartialEq)]
pub struct Compared {
    pub id: String,
    pub baseline: f64,
    /// `None`: the run didn't measure this row.
    pub measured: Option<f64>,
    pub pass: bool,
}

/// Whether `measured` ms is within the tolerance of `baseline` ms.
pub fn within(measured: f64, baseline: f64) -> bool {
    measured.is_finite() && (measured <= baseline * TOLERANCE || measured - baseline <= FLOOR_MS)
}

/// Compares every baseline row with the run's `measured` rows (id → ms). A
/// baseline row the run didn't measure fails when `complete` (every class
/// ran), so a renamed or dropped class can't leave the check quietly
/// empty; with `--only` some classes are left out by design.
pub fn compare(
    baseline: &Baseline,
    measured: &BTreeMap<String, f64>,
    complete: bool,
) -> Vec<Compared> {
    baseline
        .0
        .iter()
        .filter_map(|(id, &base)| match measured.get(id) {
            Some(&m) => Some(Compared {
                id: id.clone(),
                baseline: base,
                measured: Some(m),
                pass: within(m, base),
            }),
            None if complete => Some(Compared {
                id: id.clone(),
                baseline: base,
                measured: None,
                pass: false,
            }),
            None => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured(rows: &[(&str, f64)]) -> BTreeMap<String, f64> {
        rows.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
    }

    #[test]
    fn parses_rows_and_comments() {
        let b = Baseline::parse("# header\n\nsearch.a.p95 1.5\nsearch.b.p95   0.25 # cached\n")
            .unwrap();
        assert_eq!(b.0.len(), 2);
        assert_eq!(b.0["search.a.p95"], 1.5);
        assert_eq!(b.0["search.b.p95"], 0.25);
    }

    #[test]
    fn refuses_malformed_files() {
        for bad in [
            "",
            "# only a comment\n",
            "search.a.p95\n",
            "search.a.p95 1 2\n",
            "search.a.p95 fast\n",
            "search.a.p95 0\n",
            "search.a.p95 -1\n",
            "search.a.p95 NaN\n",
            "search.a.p95 inf\n",
            "search.a.p95 1\nsearch.a.p95 2\n",
        ] {
            assert!(Baseline::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_class_fails_only_past_both_the_ratio_and_the_floor() {
        // Over 4× and over 1 ms above: fails (a 5× keyword slowdown).
        assert!(!within(6.5, 1.3));
        // Over 4× but within 1 ms: a sub-ms class's noise passes.
        assert!(within(1.2, 0.27));
        // Over 1 ms above but within 4×: shared-runner spread passes.
        assert!(within(3.4, 1.38));
        // Exactly on either bound passes.
        assert!(within(4.0, 1.0));
        assert!(within(1.5, 0.5));
        // Just past both fails.
        assert!(!within(4.01, 1.0));
        assert!(!within(f64::NAN, 1.0));
        assert!(!within(f64::INFINITY, 1.0));
    }

    #[test]
    fn a_missing_class_fails_a_complete_run_only() {
        let b = Baseline::parse("search.a.p95 1\nsearch.b.p95 1\n").unwrap();
        let run = measured(&[("search.a.p95", 1.1), ("search.new.p95", 9.0)]);
        let full = compare(&b, &run, true);
        assert_eq!(full.len(), 2);
        assert!(full[0].pass);
        assert_eq!(full[1].id, "search.b.p95");
        assert_eq!(full[1].measured, None);
        assert!(!full[1].pass);
        let some = compare(&b, &run, false);
        assert_eq!(some.len(), 1);
        assert!(some[0].pass);
    }

    #[test]
    fn a_slow_class_fails_the_comparison() {
        let b = Baseline::parse("search.a.p95 1.3\n").unwrap();
        let c = compare(&b, &measured(&[("search.a.p95", 6.5)]), true);
        assert!(!c[0].pass);
    }

    /// The committed baseline parses and names only rows search-bench
    /// writes at 200k: its keyword classes and the API's first pages.
    #[test]
    fn the_committed_baseline_parses() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/search/baseline-200k.txt");
        let b = Baseline::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert!(b.0.len() >= 18, "{} rows", b.0.len());
        for id in b.0.keys() {
            assert!(
                id.starts_with("search.") && id.ends_with(".p95"),
                "{id} isn't a search-bench p95 row"
            );
        }
    }
}
