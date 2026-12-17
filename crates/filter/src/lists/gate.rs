//! The §20.13 sanity gates: whether a list's new version applies by itself
//! or waits for your decision.
//!
//! A version is measured by what it holds:
//! - **Content lists:** the hashes it drops and adds against the applied
//!   version.
//! - **IP lists:** the addresses it stops and starts covering, per family,
//!   and its share of public IPv4 and of global IPv6.
//!
//! A version waits when, against the applied version, it drops more than
//! [`MAX_DROP`] of what that version blocks or grows more than
//! [`MAX_GROWTH`]-fold. It also waits when it covers more than
//! [`MAX_COVERAGE_RISE`] more of public IPv4 or global IPv6 than the
//! baseline. The **baseline** is the version applied when the current
//! window opened: the window is [`WINDOW`] long, and the next one opens
//! where it ends (or at the next refresh after you accept a held
//! version). What the applied versions of a window and the one just
//! before it dropped adds up, and the list waits once that sum passes
//! [`MAX_DROP`] of the baseline, so no [`WINDOW`]-long span drops more. A
//! list that's part of the locked floor also waits when a version, or the
//! versions of those two windows together, add more than
//! [`MAX_FLOOR_GROWTH`] of what it held.
//!
//! The window's state is kept with the subscription as an opaque blob
//! ([`State::encode`]); one that doesn't decode opens a new window at the
//! applied version.

use super::IpSet;

/// The share of what the applied version (or the window's baseline)
/// blocks that a version may stop blocking.
pub const MAX_DROP: f64 = 0.5;
/// How many times larger than the applied version a version may be.
pub const MAX_GROWTH: f64 = 10.0;
/// How far a version's share of public IPv4 or global IPv6 may rise above
/// the baseline's, as a fraction of that space.
pub const MAX_COVERAGE_RISE: f64 = 0.05;
/// For a list that's part of the locked floor: the share of what it held
/// that a version, or a window's versions together, may add.
pub const MAX_FLOOR_GROWTH: f64 = 0.25;
/// How long a window lasts, in seconds.
pub const WINDOW: i64 = 30 * 86_400;

/// One version of a list, as the gate reads it.
#[derive(Debug, Clone, Copy)]
pub enum Version<'a> {
    /// Hashes in order, each once (as `parse_hashes` writes them).
    Content(&'a [[u8; 20]]),
    Ip(&'a IpSet),
}

/// How big a version is, per measure: entries for a content list; IPv4
/// and IPv6 addresses for an IP list, with its shares of public IPv4 and
/// global IPv6.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Measure {
    pub a: f64,
    pub b: f64,
    pub v4_share: f64,
    pub v6_share: f64,
}

impl Measure {
    pub fn of(v: Version<'_>) -> Measure {
        match v {
            Version::Content(h) => Measure {
                a: h.len() as f64,
                ..Measure::default()
            },
            Version::Ip(s) => Measure {
                a: s.v4_addresses() as f64,
                b: s.v6_addresses() as f64,
                v4_share: s.v4_public_coverage(),
                v6_share: s.v6_coverage(),
            },
        }
    }

    fn is_empty(&self) -> bool {
        self.a == 0.0 && self.b == 0.0
    }
}

/// What changed from one version to the next, per measure.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Diff {
    /// Removed (`a`, `b`) and added (`add_a`, `add_b`).
    a: f64,
    b: f64,
    add_a: f64,
    add_b: f64,
}

fn diff(old: Version<'_>, new: Version<'_>) -> Diff {
    match (old, new) {
        (Version::Content(o), Version::Content(n)) => {
            let removed = super::missing_sorted(o, n) as f64;
            let added = super::missing_sorted(n, o) as f64;
            Diff {
                a: removed,
                add_a: added,
                ..Diff::default()
            }
        }
        (Version::Ip(o), Version::Ip(n)) => {
            let (r4, r6) = o.outside(n);
            let (a4, a6) = n.outside(o);
            Diff {
                a: r4 as f64,
                b: r6 as f64,
                add_a: a4 as f64,
                add_b: a6 as f64,
            }
        }
        // A version of the other kind is all new.
        (_, n) => {
            let m = Measure::of(n);
            Diff {
                add_a: m.a,
                add_b: m.b,
                ..Diff::default()
            }
        }
    }
}

/// `part / whole` for a family the reference version has: 0 when it has
/// none. A family a list starts to cover is judged by its share of the
/// address space ([`MAX_COVERAGE_RISE`]), so it never yields an infinite
/// share.
fn share(part: f64, whole: f64) -> f64 {
    if whole > 0.0 { part / whole } else { 0.0 }
}

/// The larger of the two families' shares of `whole`.
fn shares(a: f64, b: f64, whole: &Measure) -> f64 {
    share(a, whole.a).max(share(b, whole.b))
}

/// Shares kept in a window never pass this (a hold comes far sooner); it
/// keeps every stored figure finite.
const MAX_KEPT: f64 = 1e6;

/// The window kept with a subscription.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct State {
    /// When the window opened (Unix seconds).
    pub since: i64,
    /// The baseline: the version applied when it opened.
    pub base: Measure,
    /// What the window's applied versions dropped, as shares of the
    /// baseline (the larger of the two families' for an IP list).
    pub dropped: f64,
    /// What they added, likewise.
    pub added: f64,
    /// What the window just before this one dropped and added, when this
    /// one followed it directly: any [`WINDOW`]-long span lies within two
    /// windows in a row, so the bounds count both.
    pub carried_dropped: f64,
    pub carried_added: f64,
}

const STATE_TAG: u8 = 2;
const STATE_LEN: usize = 1 + 8 + 8 * 8;

impl State {
    fn open(base: Measure, now: i64) -> State {
        State {
            since: now,
            base,
            ..State::default()
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(STATE_LEN);
        out.push(STATE_TAG);
        out.extend(self.since.to_le_bytes());
        for f in [
            self.base.a,
            self.base.b,
            self.base.v4_share,
            self.base.v6_share,
            self.dropped,
            self.added,
            self.carried_dropped,
            self.carried_added,
        ] {
            let f = if f.is_finite() {
                f.clamp(0.0, MAX_KEPT)
            } else {
                MAX_KEPT
            };
            out.extend(f.to_le_bytes());
        }
        out
    }

    /// `None` for anything that isn't a whole state with finite,
    /// non-negative figures.
    pub fn decode(data: &[u8]) -> Option<State> {
        if data.len() != STATE_LEN || data[0] != STATE_TAG {
            return None;
        }
        let since = i64::from_le_bytes(data[1..9].try_into().ok()?);
        let mut f = [0f64; 8];
        for (i, v) in f.iter_mut().enumerate() {
            let at = 9 + i * 8;
            *v = f64::from_le_bytes(data[at..at + 8].try_into().ok()?);
            if !v.is_finite() || *v < 0.0 {
                return None;
            }
        }
        Some(State {
            since,
            base: Measure {
                a: f[0],
                b: f[1],
                v4_share: f[2],
                v6_share: f[3],
            },
            dropped: f[4],
            added: f[5],
            carried_dropped: f[6],
            carried_added: f[7],
        })
    }
}

/// Why a version waits for a decision. Its `Display` is the reason the
/// app shows with the held version.
#[derive(Debug, Clone, PartialEq)]
pub enum Hold {
    Empty,
    /// A content list's version drops this share of the applied entries.
    Drops {
        pct: u64,
        n: u64,
        of: u64,
    },
    /// An IP list's version stops covering this share of the addresses
    /// the applied version covers (in either family).
    Unblocks {
        pct: u64,
    },
    /// A content list grew this many times over.
    Grew {
        k: u64,
        from: u64,
        to: u64,
    },
    /// An IP list covers this many times as many addresses.
    Wider {
        k: u64,
    },
    /// Public IPv4 share, from the baseline's to the version's (percent).
    V4Coverage {
        from: f64,
        to: f64,
    },
    /// Global IPv6 share, likewise.
    V6Coverage {
        from: f64,
        to: f64,
    },
    /// The window's versions together dropped this share of the baseline.
    Drift {
        pct: u64,
    },
    /// A floor-marked list adds `n` entries, more than a quarter of `of`.
    FloorGrowth {
        n: u64,
        of: u64,
    },
}

impl std::fmt::Display for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Hold::Empty => f.write_str("the list is empty"),
            Hold::Drops { pct, n, of } => {
                write!(f, "it drops {pct}% of its entries ({n} of {of})")
            }
            Hold::Unblocks { pct } => {
                write!(f, "it stops blocking {pct}% of the addresses it blocked")
            }
            Hold::Grew { k, from, to } => {
                write!(f, "it grew {k}-fold ({from} to {to} entries)")
            }
            Hold::Wider { k } => write!(f, "it blocks {k} times as many addresses"),
            Hold::V4Coverage { from, to } => write!(
                f,
                "it would block {} of public IPv4, up from {}",
                percent(*to),
                percent(*from)
            ),
            Hold::V6Coverage { from, to } => write!(
                f,
                "it would block {} of global IPv6, up from {}",
                percent(*to),
                percent(*from)
            ),
            Hold::Drift { pct } => write!(
                f,
                "updates in the last 30 days have dropped {pct}% of the list"
            ),
            Hold::FloorGrowth { n, of } => write!(
                f,
                "it adds {n} entries to the locked floor, more than a quarter of the {of} it had"
            ),
        }
    }
}

/// A share as a percentage with one decimal.
fn percent(share: f64) -> String {
    format!("{:.1}%", share * 100.0)
}

/// A share as a whole percentage, rounded down and capped for display.
fn pct(share: f64) -> u64 {
    (share * 100.0).clamp(0.0, 1e12) as u64
}

/// The window in force at `now`: `state` while it's open, else a new one
/// at the applied version, carrying what the last one dropped and added
/// when it follows that one directly.
fn window(state: Option<State>, applied: Measure, now: i64) -> State {
    match state {
        Some(s) if now >= s.since && now - s.since < WINDOW && !s.base.is_empty() => s,
        Some(s) if now >= s.since && now - s.since < 2 * WINDOW && !s.base.is_empty() => State {
            // Opened where the last one ended, so windows stay in a row.
            since: s.since + WINDOW,
            base: applied,
            dropped: 0.0,
            added: 0.0,
            carried_dropped: s.dropped,
            carried_added: s.added,
        },
        _ => State::open(applied, now),
    }
}

/// What the gate decided about `next`.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    /// Why it waits, or `None` when it applies.
    pub hold: Option<Hold>,
    /// The window to keep with the list if it applies.
    pub state: State,
    /// It adds to the locked floor past [`MAX_FLOOR_GROWTH`] (a floor list
    /// only): accepting it takes the effect warning and the password.
    pub floor_growth: bool,
}

/// Judges `next` against the applied version `applied` (`None` before the
/// first) and the list's kept window `state`, at `now`. `floor` is whether
/// the list is part of the locked floor.
pub fn judge(
    applied: Option<Version<'_>>,
    next: Version<'_>,
    state: Option<State>,
    floor: bool,
    now: i64,
) -> Verdict {
    let new = Measure::of(next);
    let old = applied.map(Measure::of).unwrap_or_default();
    if old.is_empty() {
        // The first version, or one after an empty one: it opens the
        // window.
        return Verdict {
            hold: new.is_empty().then_some(Hold::Empty),
            state: State::open(new, now),
            floor_growth: false,
        };
    }
    let applied = applied.expect("a non-empty applied version");
    let d = diff(applied, next);
    let win = window(state, old, now);
    let ip = matches!(next, Version::Ip(_));
    let dropped = shares(d.a, d.b, &old);
    let added = shares(d.add_a, d.add_b, &old);
    let win_dropped = win.dropped + shares(d.a, d.b, &win.base);
    let win_added = win.added + shares(d.add_a, d.add_b, &win.base);
    // Two windows in a row bound any WINDOW-long span.
    let span_dropped = win.carried_dropped + win_dropped;
    let span_added = win.carried_added + win_added;
    let floor_growth = floor && (added > MAX_FLOOR_GROWTH || span_added > MAX_FLOOR_GROWTH);
    let mut holds = Vec::new();
    if dropped > MAX_DROP {
        holds.push(if ip {
            Hold::Unblocks { pct: pct(dropped) }
        } else {
            Hold::Drops {
                pct: pct(dropped),
                n: d.a as u64,
                of: old.a as u64,
            }
        });
    }
    let grew = shares(new.a, new.b, &old);
    if old.a > 0.0 && new.a > old.a * MAX_GROWTH || old.b > 0.0 && new.b > old.b * MAX_GROWTH {
        holds.push(if ip {
            Hold::Wider { k: grew as u64 }
        } else {
            Hold::Grew {
                k: grew as u64,
                from: old.a as u64,
                to: new.a as u64,
            }
        });
    }
    if ip && new.v4_share > win.base.v4_share + MAX_COVERAGE_RISE {
        holds.push(Hold::V4Coverage {
            from: win.base.v4_share,
            to: new.v4_share,
        });
    }
    if ip && new.v6_share > win.base.v6_share + MAX_COVERAGE_RISE {
        holds.push(Hold::V6Coverage {
            from: win.base.v6_share,
            to: new.v6_share,
        });
    }
    if span_dropped > MAX_DROP {
        holds.push(Hold::Drift {
            pct: pct(span_dropped),
        });
    }
    if floor_growth {
        let (n, of) = if added > MAX_FLOOR_GROWTH {
            (d.add_a, old.a)
        } else {
            (span_added * win.base.a, win.base.a)
        };
        holds.push(Hold::FloorGrowth {
            n: n as u64,
            of: of as u64,
        });
    }
    Verdict {
        hold: holds.into_iter().next(),
        state: State {
            dropped: win_dropped,
            added: win_added,
            ..win
        },
        floor_growth,
    }
}

#[cfg(test)]
mod tests {
    use super::super::IpRange;
    use super::*;
    use proptest::prelude::*;

    const DAY: i64 = 86_400;

    fn hashes(range: std::ops::Range<u32>) -> Vec<[u8; 20]> {
        range
            .map(|i| {
                let mut h = [0u8; 20];
                h[..4].copy_from_slice(&i.to_be_bytes());
                h
            })
            .collect()
    }

    fn content(v: &[[u8; 20]]) -> Version<'_> {
        Version::Content(v)
    }

    #[test]
    fn gate_measures_dropped_entries() {
        let old = hashes(0..100);
        // Sixty of a hundred dropped waits; half applies.
        let v = judge(
            Some(content(&old)),
            content(&hashes(60..100)),
            None,
            false,
            0,
        );
        assert_eq!(
            v.hold.unwrap().to_string(),
            "it drops 60% of its entries (60 of 100)"
        );
        assert_eq!(
            judge(
                Some(content(&old)),
                content(&hashes(50..100)),
                None,
                false,
                0
            )
            .hold,
            None
        );
        // Growth past tenfold waits; tenfold applies.
        let ten = hashes(0..1000);
        assert_eq!(
            judge(Some(content(&old)), content(&ten), None, false, 0).hold,
            None
        );
        let more = hashes(0..1001);
        assert_eq!(
            judge(Some(content(&old)), content(&more), None, false, 0)
                .hold
                .unwrap()
                .to_string(),
            "it grew 10-fold (100 to 1001 entries)"
        );
        // An empty first version waits; any other first version applies.
        assert_eq!(
            judge(None, content(&[]), None, false, 0).hold,
            Some(Hold::Empty)
        );
        assert_eq!(judge(None, content(&old), None, false, 0).hold, None);
    }

    fn v4(ranges: &[(u32, u32)]) -> IpSet {
        IpSet::new(ranges.iter().map(|&(a, b)| IpRange::V4(a, b)))
    }

    /// 8.0.0.0 onwards: public space.
    const P: u32 = 0x0800_0000;

    #[test]
    fn gate_measures_ip_addresses() {
        let old = v4(&[(P, P + 255), (P + 1024, P + 1024 + 255)]);
        let v = judge(
            Some(Version::Ip(&old)),
            Version::Ip(&v4(&[(P, P + 99)])),
            None,
            false,
            0,
        );
        assert_eq!(
            v.hold.unwrap().to_string(),
            "it stops blocking 80% of the addresses it blocked"
        );
        let v = judge(
            Some(Version::Ip(&old)),
            Version::Ip(&v4(&[(P, P + 8191)])),
            None,
            false,
            0,
        );
        assert_eq!(
            v.hold.unwrap().to_string(),
            "it blocks 16 times as many addresses"
        );
        // A small change applies.
        let small = v4(&[(P, P + 255), (P + 1024, P + 1024 + 300)]);
        assert_eq!(
            judge(Some(Version::Ip(&old)), Version::Ip(&small), None, false, 0).hold,
            None
        );
    }

    /// Hashes drawn from a small space, in order and each once.
    fn hash_set() -> impl Strategy<Value = Vec<[u8; 20]>> {
        proptest::collection::btree_set(0u32..64, 1..48).prop_map(|s| {
            s.into_iter()
                .map(|i| hashes(i..i + 1)[0])
                .collect::<Vec<_>>()
        })
    }

    /// IPv4 ranges in a small public block.
    fn range_set() -> impl Strategy<Value = Vec<(u32, u32)>> {
        proptest::collection::vec((0u32..4096, 0u32..512), 1..6)
            .prop_map(|v| v.into_iter().map(|(a, n)| (P + a, P + a + n)).collect())
    }

    fn addresses(ranges: &[(u32, u32)]) -> std::collections::BTreeSet<u32> {
        ranges.iter().flat_map(|&(a, b)| a..=b).collect()
    }

    proptest! {
        /// A content version waits exactly when it drops more than half
        /// of the applied entries or grows past tenfold, by an oracle
        /// that compares the sets.
        #[test]
        fn content_gate_follows_the_sets(old in hash_set(), new in hash_set()) {
            let dropped = old.iter().filter(|h| !new.contains(h)).count();
            let expect = dropped * 2 > old.len() || new.len() > old.len() * 10;
            let v = judge(Some(content(&old)), content(&new), None, false, 0);
            prop_assert_eq!(v.hold.is_some(), expect, "{:?}", v.hold);
        }

        /// An IP version waits exactly when it stops covering more than
        /// half of the applied addresses or covers past tenfold as many,
        /// by an oracle that counts addresses.
        #[test]
        fn ip_gate_follows_the_addresses(old in range_set(), new in range_set()) {
            let (a, b) = (addresses(&old), addresses(&new));
            let dropped = a.difference(&b).count();
            let expect = dropped * 2 > a.len() || b.len() > a.len() * 10;
            let v = judge(Some(Version::Ip(&v4(&old))), Version::Ip(&v4(&new)), None, false, 0);
            prop_assert_eq!(v.hold.is_some(), expect, "{:?}", v.hold);
        }
    }

    #[test]
    fn gate_bounds_public_coverage() {
        // A broad list: 32.0.0.0 to 63.255.255.255, no special-purpose
        // range, about 14.5% of public IPv4.
        let old = v4(&[(0x2000_0000, 0x3FFF_FFFF)]);
        // Wider by under tenfold, but over five points of public IPv4.
        let wider = v4(&[(0x2000_0000, 0x4FFF_FFFF)]);
        let v = judge(Some(Version::Ip(&old)), Version::Ip(&wider), None, false, 0);
        let Some(Hold::V4Coverage { from, to }) = v.hold else {
            panic!("{v:?}");
        };
        assert!(to > from + MAX_COVERAGE_RISE);
        let why = v.hold.unwrap().to_string();
        assert!(
            why.starts_with("it would block 21.") && why.contains("of public IPv4, up from 14."),
            "{why}"
        );
        // Steps under five points each, within one window, add up against
        // the baseline.
        let step1 = v4(&[(0x2000_0000, 0x48FF_FFFF)]);
        let a = judge(Some(Version::Ip(&old)), Version::Ip(&step1), None, false, 0);
        assert_eq!(a.hold, None);
        let step2 = v4(&[(0x2000_0000, 0x51FF_FFFF)]);
        let b = judge(
            Some(Version::Ip(&step1)),
            Version::Ip(&step2),
            Some(a.state),
            false,
            DAY,
        );
        assert!(matches!(b.hold, Some(Hold::V4Coverage { .. })), "{b:?}");
        // IPv6: over five points of global unicast.
        let v6 = |lo: u128, hi: u128| IpSet::new([IpRange::V6(lo, hi)]);
        let g = 0x2000u128 << 112;
        let old6 = v6(g, g + (1 << 100));
        let wide6 = v6(g, g | (u128::MAX >> 6));
        let v = judge(
            Some(Version::Ip(&old6)),
            Version::Ip(&wide6),
            None,
            false,
            0,
        );
        assert!(
            v.hold
                .iter()
                .any(|h| matches!(h, Hold::V6Coverage { .. } | Hold::Wider { .. })),
            "{v:?}"
        );
    }

    #[test]
    fn gate_bounds_drift_since_baseline() {
        // Each step drops 40%; the second passes half of the baseline.
        let base = hashes(0..1000);
        let one = hashes(400..1000);
        let a = judge(Some(content(&base)), content(&one), None, false, 0);
        assert_eq!(a.hold, None);
        let two = hashes(640..1000);
        let b = judge(
            Some(content(&one)),
            content(&two),
            Some(a.state),
            false,
            DAY,
        );
        assert_eq!(b.hold, Some(Hold::Drift { pct: 64 }));
        assert_eq!(
            b.hold.unwrap().to_string(),
            "updates in the last 30 days have dropped 64% of the list"
        );
        // The next window, right after: it opens at the applied version
        // and counts what the last one dropped too.
        let first = judge(Some(content(&base)), content(&one), None, false, 0);
        let c = judge(
            Some(content(&one)),
            content(&two),
            Some(first.state),
            false,
            WINDOW + 1,
        );
        assert_eq!(c.state.since, WINDOW);
        assert_eq!(c.state.base.a, 600.0);
        assert!(matches!(c.hold, Some(Hold::Drift { pct: 80 })), "{c:?}");
        // Two windows on, nothing is carried.
        let d = judge(
            Some(content(&one)),
            content(&two),
            Some(first.state),
            false,
            2 * WINDOW + 1,
        );
        assert_eq!(d.hold, None);
        assert_eq!(d.state.since, 2 * WINDOW + 1);
        assert_eq!(d.state.carried_dropped, 0.0);
    }

    /// A family the baseline doesn't cover is judged by its share of the
    /// address space, and every kept figure stays finite.
    #[test]
    fn gate_judges_a_new_family_by_coverage() {
        let g = 0x2000u128 << 112;
        let v4_only = v4(&[(P, P + 255)]);
        let both = IpSet::new([IpRange::V4(P, P + 255), IpRange::V6(g, g + 255)]);
        let v = judge(
            Some(Version::Ip(&v4_only)),
            Version::Ip(&both),
            None,
            false,
            0,
        );
        assert_eq!(v.hold, None, "{v:?}");
        assert!(v.state.added.is_finite() && v.state.dropped.is_finite());
        let kept = State::decode(&v.state.encode()).expect("finite and whole");
        assert_eq!(kept.base, v.state.base);
        // Dropping that family again stops blocking all the applied
        // version blocked in it: that waits, with finite figures kept.
        let w = judge(
            Some(Version::Ip(&both)),
            Version::Ip(&v4_only),
            Some(kept),
            false,
            DAY,
        );
        assert_eq!(w.hold, Some(Hold::Unblocks { pct: 100 }), "{w:?}");
        assert!(w.state.dropped.is_finite() && w.state.dropped == 0.0);
        // A wide range in the new family waits on its coverage.
        let wide = IpSet::new([
            IpRange::V4(P, P + 255),
            IpRange::V6(g, g | (u128::MAX >> 5)),
        ]);
        let x = judge(
            Some(Version::Ip(&v4_only)),
            Version::Ip(&wide),
            None,
            false,
            0,
        );
        assert!(matches!(x.hold, Some(Hold::V6Coverage { .. })), "{x:?}");
    }

    #[test]
    fn floor_growth_is_bounded() {
        let base = hashes(0..100);
        // A quarter applies; more waits, and only on a floor list.
        let quarter = hashes(0..125);
        let v = judge(Some(content(&base)), content(&quarter), None, true, 0);
        assert_eq!((v.hold.clone(), v.floor_growth), (None, false));
        let more = hashes(0..126);
        let v = judge(Some(content(&base)), content(&more), None, true, 0);
        assert!(v.floor_growth);
        assert_eq!(
            v.hold.unwrap().to_string(),
            "it adds 26 entries to the locked floor, more than a quarter of the 100 it had"
        );
        assert_eq!(
            judge(Some(content(&base)), content(&more), None, false, 0).hold,
            None
        );
        // Small steps add up within the window, and across the next one.
        let s1 = hashes(0..115);
        let a = judge(Some(content(&base)), content(&s1), None, true, 0);
        assert_eq!(a.hold, None);
        let s2 = hashes(0..130);
        let b = judge(Some(content(&s1)), content(&s2), Some(a.state), true, DAY);
        assert!(b.floor_growth);
        assert!(matches!(b.hold, Some(Hold::FloorGrowth { n: 30, of: 100 })));
        let c = judge(
            Some(content(&s1)),
            content(&hashes(0..130)),
            Some(a.state),
            true,
            WINDOW + DAY,
        );
        assert!(c.floor_growth, "{c:?}");
    }

    #[test]
    fn state_round_trips_and_rejects_damage() {
        let s = State {
            since: 42,
            base: Measure {
                a: 1.0,
                b: 2.0,
                v4_share: 0.25,
                v6_share: 0.5,
            },
            dropped: 0.1,
            added: 0.2,
            carried_dropped: 0.3,
            carried_added: 0.4,
        };
        assert_eq!(State::decode(&s.encode()), Some(s));
        // Whatever is kept is finite.
        let huge = State {
            added: f64::INFINITY,
            ..s
        };
        assert_eq!(State::decode(&huge.encode()).unwrap().added, MAX_KEPT);
        assert_eq!(State::decode(&[]), None);
        let mut bad = s.encode();
        bad[0] = 9;
        assert_eq!(State::decode(&bad), None);
        let mut nan = s.encode();
        nan[9..17].copy_from_slice(&f64::NAN.to_le_bytes());
        assert_eq!(State::decode(&nan), None);
        assert_eq!(State::decode(&s.encode()[..20]), None);
    }

    proptest! {
        /// Whatever versions follow one another within a window, none
        /// applies that leaves less than half of the baseline's entries
        /// in place, counting from the baseline.
        #[test]
        fn window_keeps_half_of_baseline(
            steps in proptest::collection::vec((0u32..400, 0u32..400), 1..12)
        ) {
            let base = hashes(0..400);
            let mut applied = base.clone();
            let mut state = None;
            for (i, (lo, len)) in steps.into_iter().enumerate() {
                let next = hashes(lo..(lo + len));
                let v = judge(Some(content(&applied)), content(&next), state, false, i as i64 * DAY);
                if v.hold.is_none() {
                    let kept = next.iter().filter(|h| base.binary_search(h).is_ok()).count();
                    prop_assert!(kept * 2 >= base.len(), "kept {kept} of {}", base.len());
                    applied = next;
                    state = Some(v.state);
                }
            }
        }
    }
}
