//! The relative dates in a filter entry's query (`discovered:<7d`,
//! `discovered:>30d`): what a torrent's match of them does as time passes,
//! for the filter clock tick (docs/decisions/2026-12-20-X-filter-clock-aside-b.md).
//!
//! - A lower bound, `discovered:<7d` (discovered at or after `now − 7d`),
//!   is left: a torrent that matches it stops matching once it's older.
//! - An upper bound, `discovered:>30d` (discovered at or before
//!   `now − 30d`), is entered: a torrent that doesn't match it starts to.
//!
//! An entry that holds (a rule that hides or holds back, an Is adult
//! classification rule) holds more once a torrent starts matching it. One
//! that releases (an `unless`, an exception, *Always allow*, an override,
//! a Not adult classification rule) releases less once a torrent stops
//! matching it. Those crossings are the ones that can hold a torrent the
//! filter let through; the others only release, and the re-judge of every
//! stored torrent finds them.

use lodestar_search::Node;
use lodestar_search::query::{DateField, When};

/// What an entry does with the torrents its query matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// It holds them: matching more holds more.
    Holds,
    /// It releases them: matching less holds more.
    Releases,
}

/// The ages (seconds) of `node`'s relative dates whose crossing can make
/// an entry with `role` hold more. A torrent crosses an age `s` when its
/// discovery time passes `now − s`. Sorted, no repeats.
pub fn tightening_ages(node: &Node, role: Role) -> Vec<i64> {
    let mut out = Vec::new();
    walk(node, true, role, &mut out);
    out.sort_unstable();
    out.dedup();
    out
}

/// Adds the tightening ages under `node`, read with `positive` polarity
/// (false under an odd number of `-`).
fn walk(node: &Node, positive: bool, role: Role, out: &mut Vec<i64>) {
    match node {
        Node::And { of } | Node::Or { of } => {
            for n in of {
                walk(n, positive, role, out);
            }
        }
        Node::Not { of } => walk(of, !positive, role, out),
        Node::File { of } => walk(of, positive, role, out),
        Node::Date {
            field: DateField::Discovered,
            from,
            to,
        } => {
            // The entry starts matching when a term it reads positively is
            // entered, or one it reads negated is left; it stops matching
            // the other way round.
            let starts = |entered: bool| entered == positive;
            let tightens = |entered: bool| match role {
                Role::Holds => starts(entered),
                Role::Releases => !starts(entered),
            };
            if let Some(When::Ago(s)) = from
                && tightens(false)
            {
                out.push(*s);
            }
            if let Some(When::Ago(s)) = to
                && tightens(true)
            {
                out.push(*s);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ages(q: &str, role: Role) -> Vec<i64> {
        tightening_ages(&lodestar_search::parse(q).unwrap(), role)
    }

    const D: i64 = 86_400;

    /// A rule that holds holds more as torrents enter an upper bound; an
    /// entry that releases releases less as they leave a lower bound.
    #[test]
    fn each_role_tightens_one_way() {
        assert_eq!(ages("discovered:>30d", Role::Holds), [30 * D]);
        assert_eq!(ages("discovered:<7d", Role::Holds), [0i64; 0]);
        assert_eq!(ages("discovered:<7d", Role::Releases), [7 * D]);
        assert_eq!(ages("discovered:>30d", Role::Releases), [0i64; 0]);
    }

    /// A negated term counts the other way.
    #[test]
    fn a_negated_term_counts_the_other_way() {
        assert_eq!(ages("movie -discovered:<7d", Role::Holds), [7 * D]);
        assert_eq!(ages("-discovered:>30d", Role::Releases), [30 * D]);
        assert_eq!(ages("-(-discovered:>30d)", Role::Holds), [30 * D]);
    }

    /// A term read both ways counts both ways; repeats count once.
    #[test]
    fn terms_under_both_polarities_and_repeats() {
        assert_eq!(
            ages("discovered:<7d OR -discovered:<7d", Role::Holds),
            [7 * D]
        );
        assert_eq!(
            ages(
                "discovered:>2d (discovered:>2d OR discovered:<1d)",
                Role::Holds
            ),
            [2 * D]
        );
    }

    /// Absolute dates, `seen:` and the rest don't read the clock.
    #[test]
    fn other_terms_read_no_clock() {
        for q in [
            "discovered:2026-01-01",
            "seen:<7d",
            "movie",
            "time:08:00..09:00",
        ] {
            let n = lodestar_search::parse(q).unwrap();
            assert!(!reads_clock(&n), "{q}");
        }
        assert!(reads_clock(
            &lodestar_search::parse("discovered:<7d").unwrap()
        ));
    }
}
