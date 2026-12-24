//! The §20.13 sanity gates: whether a list's new version applies by itself
//! or waits for your decision.
//!
//! A version is measured by what it holds:
//! - **Content lists:** the hashes it drops and adds against the applied
//!   version.
//! - **IP lists:** the globally reachable addresses it stops and starts
//!   covering, per family (IPv4 without the special-purpose ranges, IPv6
//!   within `2000::/3`), the applied ranges it leaves not wholly covered,
//!   and its share of public IPv4 and of global IPv6.
//!
//! Against the applied version, a version waits when it drops more than
//! [`MAX_DROP`] of what that version blocks (or of its ranges) or grows
//! more than [`MAX_GROWTH`]-fold.
//!
//! **Over 30 days.** Each applied version leaves a sample of up to
//! [`SAMPLE`] of its entries (for an IP list, addresses: half drawn by
//! address, half by range, per family), chosen at random and kept for
//! [`WINDOW`]. A version applied within [`KEEP_EVERY`] of the newest
//! sample leaves none when it applies; once it has been in force that
//! long, the next refresh or accept samples it. A version waits when it
//! lacks more than [`MAX_DROP`] of any kept sample: of a version applied
//! over the last [`WINDOW`], or of the one in force when that began.
//!
//! **Accepting** a held version opens a new window at it, at the accept.
//! It keeps each sample the accepted version lacks at most [`MAX_DROP`]
//! of, after sampling the version in force when one is due, and samples
//! the accepted version when one is due.
//!
//! An IP list's version also waits when it covers more than
//! [`MAX_COVERAGE_RISE`] more of public IPv4 or global IPv6 than the least
//! of those kept versions did.
//!
//! **Windows** of [`WINDOW`] follow one another from the first version;
//! one opens afresh when you accept a held version, or after a whole
//! window without a refresh. A list that's part of the
//! locked floor waits when a version, or the versions of a window and the
//! one before it together, add more than [`MAX_FLOOR_GROWTH`] of what it
//! held, and when it adds anything after an applied version that held
//! nothing.
//!
//! The window is kept with the subscription as an opaque blob
//! ([`State::encode`]); one that doesn't decode opens a new window at the
//! applied version.

use lodestar_store::ListCounts;

use super::IpSet;

/// The share of what the applied version, or a window's sample, holds
/// that a version may stop blocking.
pub const MAX_DROP: f64 = 0.5;
/// How many times larger than the applied version a version may be.
pub const MAX_GROWTH: f64 = 10.0;
/// How far a version's share of public IPv4 or global IPv6 may rise above
/// the windows' opening versions', as a fraction of that space.
pub const MAX_COVERAGE_RISE: f64 = 0.05;
/// For a list that's part of the locked floor: the share of what it held
/// that a version, or a window's versions together, may add.
pub const MAX_FLOOR_GROWTH: f64 = 0.25;
/// How long a window lasts, in seconds.
pub const WINDOW: i64 = 30 * 86_400;
/// Entries a window's sample keeps, at most. An IP list's are split four
/// ways: per family, by address and by range.
pub const SAMPLE: usize = 256;
const SAMPLE_PART: usize = SAMPLE / 4;

/// One version of a list, as the gate reads it.
#[derive(Debug, Clone, Copy)]
pub enum Version<'a> {
    /// Hashes in order, each once (as `parse_hashes` writes them).
    Content(&'a [[u8; 20]]),
    Ip(&'a IpSet),
}

/// A version prepared for judging: an IP list's public part.
enum Prepared<'a> {
    Content(&'a [[u8; 20]]),
    Ip { all: &'a IpSet, public: IpSet },
}

impl<'a> Prepared<'a> {
    fn of(v: Version<'a>) -> Prepared<'a> {
        match v {
            Version::Content(h) => Prepared::Content(h),
            Version::Ip(s) => Prepared::Ip {
                all: s,
                public: s.public(),
            },
        }
    }

    /// It holds no entry at all (special-purpose ranges count here).
    fn holds_nothing(&self) -> bool {
        match self {
            Prepared::Content(h) => h.is_empty(),
            Prepared::Ip { all, .. } => all.is_empty(),
        }
    }

    fn measure(&self) -> Measure {
        match self {
            Prepared::Content(h) => Measure {
                a: h.len() as f64,
                ..Measure::default()
            },
            Prepared::Ip { all, public } => Measure {
                a: public.v4_addresses() as f64,
                b: public.v6_addresses() as f64,
                v4_share: all.v4_public_coverage(),
                v6_share: all.v6_coverage(),
            },
        }
    }
}

/// How big a version is, per measure: entries for a content list; public
/// IPv4 and global IPv6 addresses for an IP list, with its shares of
/// public IPv4 and global IPv6.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Measure {
    pub a: f64,
    pub b: f64,
    pub v4_share: f64,
    pub v6_share: f64,
}

impl Measure {
    pub fn of(v: Version<'_>) -> Measure {
        Prepared::of(v).measure()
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
    /// For IP lists: the old version's public ranges the new one doesn't
    /// wholly cover, and how many it had.
    ranges_gone: f64,
    ranges: f64,
}

fn diff(old: &Prepared<'_>, new: &Prepared<'_>) -> Diff {
    match (old, new) {
        (Prepared::Content(o), Prepared::Content(n)) => Diff {
            a: super::missing_sorted(o, n) as f64,
            add_a: super::missing_sorted(n, o) as f64,
            ..Diff::default()
        },
        (Prepared::Ip { public: o, .. }, Prepared::Ip { public: n, .. }) => {
            let (r4, r6) = o.outside(n);
            let (a4, a6) = n.outside(o);
            Diff {
                a: r4 as f64,
                b: r6 as f64,
                add_a: a4 as f64,
                add_b: a6 as f64,
                ranges_gone: n.uncovered(o) as f64,
                ranges: o.len() as f64,
            }
        }
        // A version of the other kind is all new.
        (_, n) => {
            let m = n.measure();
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

/// A window's sample of the entries a version held.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Sample {
    #[default]
    None,
    Content(Vec<[u8; 20]>),
    /// Addresses drawn by address and by range, per family.
    Ip {
        v4: Vec<u32>,
        v4_ranges: Vec<u32>,
        v6: Vec<u128>,
        v6_ranges: Vec<u128>,
    },
}

/// A small generator for the sample, seeded from the system.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u128) -> u128 {
        let r = (u128::from(self.next()) << 64) | u128::from(self.next());
        if n == 0 { 0 } else { r % n }
    }
}

/// A seed for the sample, from the system's randomness.
pub fn fresh_seed() -> u64 {
    getrandom::u64().unwrap_or_else(|_| {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(0x5EED);
        h.finish()
    })
}

/// `want` more addresses from `ranges` (in order, disjoint), drawn by
/// address (`by_range` false) or by range, each once and none of `have`.
fn draw_points<T>(
    ranges: &[(T, T)],
    have: &[T],
    want: usize,
    by_range: bool,
    rng: &mut Rng,
) -> Vec<T>
where
    T: Copy + Ord + Into<u128> + TryFrom<u128>,
{
    let size = |&(a, b): &(T, T)| -> u128 {
        let (a, b): (u128, u128) = (a.into(), b.into());
        if a > b { 0 } else { (b - a).saturating_add(1) }
    };
    if ranges.is_empty() || want == 0 {
        return Vec::new();
    }
    // A few more draws than wanted, as draws can repeat.
    let tries = want.saturating_mul(4);
    let mut picks: Vec<u128> = Vec::with_capacity(tries);
    if by_range {
        for _ in 0..tries {
            let r = &ranges[rng.below(ranges.len() as u128) as usize];
            let n = size(r);
            if n > 0 {
                picks.push(r.0.into() + rng.below(n));
            }
        }
    } else {
        let total: u128 = ranges.iter().fold(0u128, |n, r| n.saturating_add(size(r)));
        if total == 0 {
            return Vec::new();
        }
        // Offsets into the ranges laid end to end, walked once in order.
        let mut at: Vec<u128> = (0..tries).map(|_| rng.below(total)).collect();
        at.sort_unstable();
        let (mut base, mut next) = (0u128, at.iter().peekable());
        for r in ranges {
            let n = size(r);
            while let Some(&&o) = next.peek() {
                if o >= base.saturating_add(n) {
                    break;
                }
                picks.push(r.0.into() + (o - base));
                next.next();
            }
            base = base.saturating_add(n);
        }
        // Back in a random order, so the first `want` aren't the lowest.
        for i in (1..picks.len()).rev() {
            let j = rng.below(i as u128 + 1) as usize;
            picks.swap(i, j);
        }
    }
    let mut out: Vec<T> = Vec::new();
    for p in picks {
        if out.len() >= want {
            break;
        }
        if let Ok(p) = T::try_from(p)
            && !have.contains(&p)
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    out
}

impl Sample {
    /// A sample of up to [`SAMPLE`] of `v`'s entries, chosen at random
    /// (all of them when it holds fewer).
    fn draw(v: &Prepared<'_>, rng: &mut Rng) -> Sample {
        match v {
            Prepared::Content(h) => {
                if h.len() <= SAMPLE {
                    return Sample::Content(h.to_vec());
                }
                let mut out: Vec<[u8; 20]> = Vec::with_capacity(SAMPLE);
                let mut tries = 0;
                while out.len() < SAMPLE && tries < SAMPLE * 8 {
                    tries += 1;
                    let e = h[rng.below(h.len() as u128) as usize];
                    if !out.contains(&e) {
                        out.push(e);
                    }
                }
                out.sort_unstable();
                Sample::Content(out)
            }
            Prepared::Ip { public, .. } => Sample::Ip {
                v4: draw_points(public.v4_list(), &[], SAMPLE_PART, false, rng),
                v4_ranges: draw_points(public.v4_list(), &[], SAMPLE_PART, true, rng),
                v6: draw_points(public.v6_list(), &[], SAMPLE_PART, false, rng),
                v6_ranges: draw_points(public.v6_list(), &[], SAMPLE_PART, true, rng),
            },
        }
    }

    /// The largest share of one part of the sample that `v` lacks.
    fn lacking(&self, v: &Prepared<'_>) -> f64 {
        let part = |n: usize, gone: usize| share(gone as f64, n as f64);
        match (self, v) {
            (Sample::Content(s), Prepared::Content(h)) => part(
                s.len(),
                s.iter().filter(|e| h.binary_search(e).is_err()).count(),
            ),
            (
                Sample::Ip {
                    v4,
                    v4_ranges,
                    v6,
                    v6_ranges,
                },
                Prepared::Ip { all, .. },
            ) => {
                let gone4 = |k: &[u32]| {
                    part(
                        k.len(),
                        k.iter()
                            .filter(|p| !all.contains(std::net::Ipv4Addr::from(**p).into()))
                            .count(),
                    )
                };
                let gone6 = |k: &[u128]| {
                    part(
                        k.len(),
                        k.iter()
                            .filter(|p| !all.contains(std::net::Ipv6Addr::from(**p).into()))
                            .count(),
                    )
                };
                gone4(v4)
                    .max(gone4(v4_ranges))
                    .max(gone6(v6))
                    .max(gone6(v6_ranges))
            }
            _ => 0.0,
        }
    }

    fn encode(&self, out: &mut Vec<u8>) {
        let len = |n: usize| (n.min(SAMPLE) as u16).to_le_bytes();
        match self {
            Sample::None => out.push(0),
            Sample::Content(h) => {
                out.push(1);
                out.extend(len(h.len()));
                for e in h.iter().take(SAMPLE) {
                    out.extend(e);
                }
            }
            Sample::Ip {
                v4,
                v4_ranges,
                v6,
                v6_ranges,
            } => {
                out.push(2);
                for n in [v4.len(), v4_ranges.len(), v6.len(), v6_ranges.len()] {
                    out.extend(len(n));
                }
                for p in v4.iter().chain(v4_ranges).take(2 * SAMPLE) {
                    out.extend(p.to_le_bytes());
                }
                for p in v6.iter().chain(v6_ranges).take(2 * SAMPLE) {
                    out.extend(p.to_le_bytes());
                }
            }
        }
    }

    /// Reads a sample from the front of `data`; `None` when it isn't one.
    fn decode(data: &mut &[u8]) -> Option<Sample> {
        fn take<'a>(data: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
            if data.len() < n {
                return None;
            }
            let (head, rest) = data.split_at(n);
            *data = rest;
            Some(head)
        }
        fn count(data: &mut &[u8]) -> Option<usize> {
            let n = u16::from_le_bytes(take(data, 2)?.try_into().ok()?) as usize;
            (n <= SAMPLE).then_some(n)
        }
        match take(data, 1)?[0] {
            0 => Some(Sample::None),
            1 => {
                let n = count(data)?;
                let raw = take(data, n * 20)?;
                Some(Sample::Content(
                    raw.chunks_exact(20)
                        .map(|c| <[u8; 20]>::try_from(c).expect("20 bytes"))
                        .collect(),
                ))
            }
            2 => {
                let (n4, n4r, n6, n6r) = (count(data)?, count(data)?, count(data)?, count(data)?);
                let mut v4 = |n| -> Option<Vec<u32>> {
                    Some(
                        take(data, n * 4)?
                            .chunks_exact(4)
                            .map(|c| u32::from_le_bytes(c.try_into().expect("4 bytes")))
                            .collect(),
                    )
                };
                let (a, b) = (v4(n4)?, v4(n4r)?);
                let mut v6 = |n| -> Option<Vec<u128>> {
                    Some(
                        take(data, n * 16)?
                            .chunks_exact(16)
                            .map(|c| u128::from_le_bytes(c.try_into().expect("16 bytes")))
                            .collect(),
                    )
                };
                let (c, d) = (v6(n6)?, v6(n6r)?);
                Some(Sample::Ip {
                    v4: a,
                    v4_ranges: b,
                    v6: c,
                    v6_ranges: d,
                })
            }
            _ => None,
        }
    }
}

/// A sample of one applied version, kept for [`WINDOW`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Kept {
    /// When the version applied (Unix seconds).
    pub at: i64,
    /// Its shares of public IPv4 and global IPv6.
    pub v4_share: f64,
    pub v6_share: f64,
    pub sample: Sample,
}

/// The window kept with a subscription.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct State {
    /// When the window opened (Unix seconds).
    pub since: i64,
    /// The version applied when it opened.
    pub base: Measure,
    /// What the window's applied versions added, as shares of the base
    /// (the larger of the two families' for an IP list).
    pub added: f64,
    /// What the window before this one added, when this one followed it
    /// directly.
    pub carried_added: f64,
    /// Samples of the versions applied over the last [`WINDOW`], oldest
    /// first, with the one in force when it began.
    pub kept: Vec<Kept>,
    /// The applied version has a sample of its own in `kept`.
    pub applied_sampled: bool,
}

const STATE_TAG: u8 = 4;
const FIXED_LEN: usize = 1 + 8 + 8 * 6 + 1 + 2;
/// A version applied within this long of the newest kept sample shares
/// it.
pub const KEEP_EVERY: i64 = 12 * 3600;
/// Samples kept at most.
const MAX_KEPT_SAMPLES: usize = 64;

fn finite(f: f64) -> f64 {
    if f.is_finite() {
        f.clamp(0.0, MAX_KEPT)
    } else {
        MAX_KEPT
    }
}

impl State {
    fn open(v: &Prepared<'_>, now: i64, rng: &mut Rng) -> State {
        State {
            since: now,
            base: v.measure(),
            kept: vec![Kept::of(v, now, rng)],
            applied_sampled: true,
            ..State::default()
        }
    }

    /// Whether the newest sample is at least [`KEEP_EVERY`] older than
    /// `now`, or there is none.
    fn due(&self, now: i64) -> bool {
        self.kept
            .last()
            .is_none_or(|k| now.saturating_sub(k.at) >= KEEP_EVERY)
    }

    /// Keeps a sample of `v`, applied at `now`, when one is due; then keeps
    /// only what covers the last [`WINDOW`] (with the newest sample older
    /// than that).
    fn keep(&mut self, v: &Prepared<'_>, now: i64, rng: &mut Rng) {
        self.applied_sampled = self.due(now);
        if self.applied_sampled {
            self.kept.push(Kept::of(v, now, rng));
        }
        self.prune(now);
    }

    /// Keeps the samples that cover the last [`WINDOW`] at `now`, with the
    /// newest older than that (the version in force when it began). A
    /// sample dated past `now` counts as taken `now`.
    fn prune(&mut self, now: i64) {
        for k in &mut self.kept {
            k.at = k.at.min(now);
        }
        let start = now.saturating_sub(WINDOW);
        let before = self.kept.iter().filter(|k| k.at <= start).count();
        if before > 1 {
            self.kept.drain(..before - 1);
        }
        if self.kept.len() > MAX_KEPT_SAMPLES {
            let extra = self.kept.len() - MAX_KEPT_SAMPLES;
            self.kept.drain(..extra);
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let kept = &self.kept[self.kept.len().saturating_sub(MAX_KEPT_SAMPLES)..];
        let mut out = Vec::with_capacity(FIXED_LEN + kept.len() * (32 + SAMPLE * 20));
        out.push(STATE_TAG);
        out.extend(self.since.to_le_bytes());
        for f in [
            self.base.a,
            self.base.b,
            self.base.v4_share,
            self.base.v6_share,
            self.added,
            self.carried_added,
        ] {
            out.extend(finite(f).to_le_bytes());
        }
        out.push(u8::from(self.applied_sampled));
        out.extend((kept.len() as u16).to_le_bytes());
        for k in kept {
            out.extend(k.at.to_le_bytes());
            out.extend(finite(k.v4_share).to_le_bytes());
            out.extend(finite(k.v6_share).to_le_bytes());
            k.sample.encode(&mut out);
        }
        out
    }

    /// `None` for anything that isn't a whole state with finite,
    /// non-negative figures and well-formed samples.
    pub fn decode(data: &[u8]) -> Option<State> {
        if data.len() < FIXED_LEN || data[0] != STATE_TAG {
            return None;
        }
        let num = |b: &[u8]| -> Option<f64> {
            let v = f64::from_le_bytes(b.try_into().ok()?);
            (v.is_finite() && v >= 0.0).then_some(v)
        };
        let since = i64::from_le_bytes(data[1..9].try_into().ok()?);
        let mut f = [0f64; 6];
        for (i, v) in f.iter_mut().enumerate() {
            let at = 9 + i * 8;
            *v = num(&data[at..at + 8])?;
        }
        let applied_sampled = match data[FIXED_LEN - 3] {
            0 => false,
            1 => true,
            _ => return None,
        };
        let n = u16::from_le_bytes(data[FIXED_LEN - 2..FIXED_LEN].try_into().ok()?) as usize;
        if n > MAX_KEPT_SAMPLES {
            return None;
        }
        let mut rest = &data[FIXED_LEN..];
        let mut kept = Vec::with_capacity(n);
        for _ in 0..n {
            if rest.len() < 24 {
                return None;
            }
            let at = i64::from_le_bytes(rest[..8].try_into().ok()?);
            let (v4_share, v6_share) = (num(&rest[8..16])?, num(&rest[16..24])?);
            rest = &rest[24..];
            let sample = Sample::decode(&mut rest)?;
            kept.push(Kept {
                at,
                v4_share,
                v6_share,
                sample,
            });
        }
        if !rest.is_empty() {
            return None;
        }
        Some(State {
            since,
            base: Measure {
                a: f[0],
                b: f[1],
                v4_share: f[2],
                v6_share: f[3],
            },
            added: f[4],
            carried_added: f[5],
            kept,
            applied_sampled,
        })
    }
}

impl Kept {
    fn of(v: &Prepared<'_>, at: i64, rng: &mut Rng) -> Kept {
        let m = v.measure();
        Kept {
            at,
            v4_share: m.v4_share,
            v6_share: m.v6_share,
            sample: Sample::draw(v, rng),
        }
    }
}

/// Why a version waits for a decision. Its `Display` is the reason the
/// app shows with the held version.
#[derive(Debug, Clone, PartialEq)]
pub enum Hold {
    Empty,
    /// It holds more entries than a list keeps, where the applied version
    /// was whole: this many don't fit.
    Cut {
        n: u64,
    },
    /// This share of its lines doesn't read, against the applied
    /// version's, where that's known.
    Unreadable {
        pct: u64,
        from: Option<u64>,
    },
    /// A content list's version drops this share of the applied entries.
    Drops {
        pct: u64,
        n: u64,
        of: u64,
    },
    /// An IP list's version stops covering this share of the public
    /// addresses the applied version covers (in either family).
    Unblocks {
        pct: u64,
    },
    /// An IP list's version leaves this share of the
    /// applied version's public ranges.
    UnblocksRanges {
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
    /// Public IPv4 share, from the windows' lower one to the version's.
    V4Coverage {
        from: f64,
        to: f64,
    },
    /// Global IPv6 share, likewise.
    V6Coverage {
        from: f64,
        to: f64,
    },
    /// The version lacks this share of a window's sample.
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
            Hold::Cut { n } => write!(
                f,
                "it's too long: {} entries past the {} a list can hold",
                thousands(*n),
                thousands(super::MAX_ENTRIES as u64)
            ),
            Hold::Unreadable { pct, from } => {
                write!(f, "{pct}% of its lines couldn't be read")?;
                match from {
                    Some(from) => write!(f, ", up from {from}%"),
                    None => Ok(()),
                }
            }
            Hold::Drops { pct, n, of } => {
                let (n, of) = (thousands(*n), thousands(*of));
                write!(f, "it drops {pct}% of its entries ({n} of {of})")
            }
            Hold::Unblocks { pct } => {
                write!(f, "it stops blocking {pct}% of the addresses it blocked")
            }
            Hold::UnblocksRanges { pct } => {
                write!(f, "it stops blocking {pct}% of the ranges it blocked")
            }
            Hold::Grew { k, from, to } => {
                let (k, from, to) = (thousands(*k), thousands(*from), thousands(*to));
                write!(f, "it grew {k}-fold ({from} to {to} entries)")
            }
            Hold::Wider { k } => write!(f, "it blocks {} times as many addresses", thousands(*k)),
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
                "it adds {} entries to the locked floor, more than a quarter of the {} it had",
                thousands(*n),
                thousands(*of)
            ),
        }
    }
}

/// `4000000` as `4,000,000`.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A share as a percentage with one decimal.
fn percent(share: f64) -> String {
    format!("{:.1}%", share * 100.0)
}

/// A share as a whole percentage, rounded down and capped for display.
fn pct(share: f64) -> u64 {
    (share * 100.0).clamp(0.0, 1e12) as u64
}

/// The window in force at `now`: `state` while it's open; the next one,
/// opened where it ended, at the applied version `applied`, when that
/// follows directly; else a new one at `applied`. Samples carry over. The
/// applied version gets a sample of its own, dated `now`, when it has none
/// and one is due; a state without any samples gets one of `applied`,
/// dated [`KEEP_EVERY`] earlier than `now`.
fn window(state: Option<State>, applied: &Prepared<'_>, now: i64, rng: &mut Rng) -> State {
    let age = |s: &State| now.checked_sub(s.since).filter(|a| *a >= 0);
    let mut s = match state {
        Some(s) if age(&s).is_some_and(|a| a < WINDOW) && !s.base.is_empty() => s,
        Some(s) if age(&s).is_some_and(|a| a < 2 * WINDOW) && !s.base.is_empty() => State {
            since: s.since + WINDOW,
            base: applied.measure(),
            added: 0.0,
            carried_added: s.added,
            kept: s.kept,
            applied_sampled: s.applied_sampled,
        },
        Some(s) => State {
            since: now,
            base: applied.measure(),
            kept: s.kept,
            applied_sampled: s.applied_sampled,
            ..State::default()
        },
        None => State {
            since: now,
            base: applied.measure(),
            ..State::default()
        },
    };
    s.prune(now);
    if s.kept.is_empty() {
        s.kept
            .push(Kept::of(applied, now.saturating_sub(KEEP_EVERY), rng));
        s.applied_sampled = true;
    } else if !s.applied_sampled && s.due(now) {
        s.kept.push(Kept::of(applied, now, rng));
        s.applied_sampled = true;
        s.prune(now);
    }
    s
}

/// The window to keep once you accept `version` in place of the applied
/// version `applied` at `now`: a new window at it. The applied version is
/// sampled first when it has no sample and one is due; then the kept
/// samples `version` lacks more than [`MAX_DROP`] of go, and `version`
/// is sampled when one is due (else once it has been in force
/// [`KEEP_EVERY`]).
pub fn accepted(
    state: Option<State>,
    applied: Option<Version<'_>>,
    version: Version<'_>,
    now: i64,
) -> State {
    accepted_seeded(state, applied, version, now, fresh_seed())
}

/// [`accepted`], drawing any sample from `seed`.
pub fn accepted_seeded(
    state: Option<State>,
    applied: Option<Version<'_>>,
    version: Version<'_>,
    now: i64,
    seed: u64,
) -> State {
    let mut rng = Rng(seed);
    let p = Prepared::of(version);
    let Some(mut s) = state else {
        return State::open(&p, now, &mut rng);
    };
    s.prune(now);
    if let Some(a) = applied
        && !s.applied_sampled
        && s.due(now)
    {
        s.kept.push(Kept::of(&Prepared::of(a), now, &mut rng));
    }
    let mut out = State {
        since: now,
        base: p.measure(),
        kept: s
            .kept
            .into_iter()
            .filter(|k| k.sample.lacking(&p) <= MAX_DROP)
            .collect(),
        ..State::default()
    };
    out.keep(&p, now, &mut rng);
    out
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

/// The share of a version's lines that may not read before it can wait.
pub const MAX_UNREADABLE: f64 = 0.10;

/// Judges how `next` read against how the applied version did (`None`
/// before the first): a version that's cut short waits when the applied
/// one wasn't, and so does one with more than [`MAX_UNREADABLE`] of its
/// lines unreadable and more than twice the applied version's share.
pub fn judge_reading(applied: Option<ListCounts>, next: ListCounts) -> Option<Hold> {
    let applied = applied?;
    if next.truncated > 0 && applied.truncated == 0 {
        return Some(Hold::Cut {
            n: next.truncated.unsigned_abs(),
        });
    }
    let unread = |c: ListCounts| {
        if c.lines > 0 {
            c.invalid as f64 / c.lines as f64
        } else {
            0.0
        }
    };
    let (from, to) = (unread(applied), unread(next));
    (to > MAX_UNREADABLE && to > 2.0 * from).then(|| Hold::Unreadable {
        pct: pct(to),
        // No lines: its counts aren't known.
        from: (applied.lines > 0).then(|| pct(from)),
    })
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
    judge_seeded(applied, next, state, floor, now, fresh_seed())
}

/// [`judge`], drawing any sample from `seed`.
pub fn judge_seeded(
    applied: Option<Version<'_>>,
    next: Version<'_>,
    state: Option<State>,
    floor: bool,
    now: i64,
    seed: u64,
) -> Verdict {
    let mut rng = Rng(seed);
    let new_p = Prepared::of(next);
    let new = new_p.measure();
    let Some(applied) = applied else {
        // The first version opens the window.
        return Verdict {
            hold: new_p.holds_nothing().then_some(Hold::Empty),
            state: State::open(&new_p, now, &mut rng),
            floor_growth: false,
        };
    };
    let old_p = Prepared::of(applied);
    let old = old_p.measure();
    if old_p.holds_nothing() {
        // An applied version that held nothing (one you accepted): the
        // next opens the window. A floor list that gains entries from
        // nothing takes the password.
        let floor_growth = floor && !new_p.holds_nothing();
        let hold = if new_p.holds_nothing() {
            Some(Hold::Empty)
        } else if floor_growth {
            Some(Hold::FloorGrowth {
                n: (new.a + new.b) as u64,
                of: 0,
            })
        } else {
            None
        };
        return Verdict {
            hold,
            state: State::open(&new_p, now, &mut rng),
            floor_growth,
        };
    }
    let d = diff(&old_p, &new_p);
    let win = window(state, &old_p, now, &mut rng);
    let ip = matches!(next, Version::Ip(_));
    let dropped = shares(d.a, d.b, &old);
    let added = shares(d.add_a, d.add_b, &old);
    let ranges_gone = share(d.ranges_gone, d.ranges);
    let win_added = win.added + shares(d.add_a, d.add_b, &win.base);
    // Two windows in a row bound any WINDOW-long span.
    let span_added = win.carried_added + win_added;
    // Against every version applied over the last WINDOW.
    let lacking = win
        .kept
        .iter()
        .map(|k| k.sample.lacking(&new_p))
        .fold(0.0, f64::max);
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
    if ranges_gone > MAX_DROP {
        holds.push(Hold::UnblocksRanges {
            pct: pct(ranges_gone),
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
    let lowest = |f: fn(&Kept) -> f64| win.kept.iter().map(f).fold(f64::INFINITY, f64::min);
    let v4_from = lowest(|k| k.v4_share).min(old.v4_share);
    if ip && new.v4_share > v4_from + MAX_COVERAGE_RISE {
        holds.push(Hold::V4Coverage {
            from: v4_from,
            to: new.v4_share,
        });
    }
    let v6_from = lowest(|k| k.v6_share).min(old.v6_share);
    if ip && new.v6_share > v6_from + MAX_COVERAGE_RISE {
        holds.push(Hold::V6Coverage {
            from: v6_from,
            to: new.v6_share,
        });
    }
    if lacking > MAX_DROP {
        holds.push(Hold::Drift { pct: pct(lacking) });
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
    let mut state = State {
        added: win_added,
        ..win
    };
    state.keep(&new_p, now, &mut rng);
    Verdict {
        hold: holds.into_iter().next(),
        state,
        floor_growth,
    }
}

#[cfg(test)]
mod tests;
