use super::super::IpRange;
use super::*;
use proptest::prelude::*;

const DAY: i64 = 86_400;
const SEED: u64 = 0x5A5A_1234;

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

fn judge(
    applied: Option<Version<'_>>,
    next: Version<'_>,
    state: Option<State>,
    floor: bool,
    now: i64,
) -> Verdict {
    judge_seeded(applied, next, state, floor, now, SEED)
}

fn v4(ranges: &[(u32, u32)]) -> IpSet {
    IpSet::new(ranges.iter().map(|&(a, b)| IpRange::V4(a, b)))
}

/// 8.0.0.0 onwards: public space.
const P: u32 = 0x0800_0000;

const fn net(a: u8, b: u8, c: u8, d: u8, len: u32) -> (u32, u32) {
    let lo = u32::from_be_bytes([a, b, c, d]);
    (lo, lo | (u32::MAX >> len))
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
        "it grew 10-fold (100 to 1,001 entries)"
    );
    // An empty first version waits; any other first version applies.
    assert_eq!(
        judge(None, content(&[]), None, false, 0).hold,
        Some(Hold::Empty)
    );
    assert_eq!(judge(None, content(&old), None, false, 0).hold, None);
}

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

/// Special-purpose space counts for nothing: a list made mostly of it is
/// judged by its public ranges.
#[test]
fn gate_counts_public_addresses_only() {
    let reserved = [
        net(0, 0, 0, 0, 8),
        net(10, 0, 0, 0, 8),
        net(127, 0, 0, 0, 8),
        net(224, 0, 0, 0, 3),
    ];
    let public: Vec<(u32, u32)> = (0..40u32)
        .map(|i| (P + i * 4096, P + i * 4096 + 1023))
        .collect();
    let old = v4(&[&reserved[..], &public[..]].concat());
    let kept = v4(&[&reserved[..], &public[..15]].concat());
    let v = judge(Some(Version::Ip(&old)), Version::Ip(&kept), None, false, 0);
    assert_eq!(v.hold, Some(Hold::Unblocks { pct: 62 }), "{:?}", v.hold);
    // Reserved space alone may come and go.
    let fewer = v4(&[&reserved[..2], &public[..]].concat());
    let v = judge(Some(Version::Ip(&old)), Version::Ip(&fewer), None, false, 0);
    assert_eq!(v.hold, None, "{:?}", v.hold);
}

/// A version that keeps most addresses but leaves most of the applied
/// ranges waits too.
#[test]
fn gate_bounds_ranges() {
    let mut ranges: Vec<(u32, u32)> = (0..30u32)
        .map(|i| (P + i * 1024, P + i * 1024 + 15))
        .collect();
    ranges.push((P + 1_000_000, P + 1_000_000 + 65_535));
    let old = v4(&ranges);
    let new = v4(&[&ranges[..10], &ranges[30..]].concat());
    let v = judge(Some(Version::Ip(&old)), Version::Ip(&new), None, false, 0);
    assert_eq!(
        v.hold.clone().unwrap().to_string(),
        "it stops blocking 64% of the ranges it blocked",
        "{v:?}"
    );
}

#[test]
fn gate_bounds_public_coverage() {
    // A broad list: 32.0.0.0 to 63.255.255.255, no special-purpose range,
    // about 14.5% of public IPv4.
    let old = v4(&[(0x2000_0000, 0x3FFF_FFFF)]);
    // Wider by under tenfold, but over five points of public IPv4.
    let wider = v4(&[(0x2000_0000, 0x4FFF_FFFF)]);
    let v = judge(Some(Version::Ip(&old)), Version::Ip(&wider), None, false, 0);
    let why = v.hold.clone().unwrap().to_string();
    assert!(
        why.starts_with("it would block 21.") && why.contains("of public IPv4, up from 14."),
        "{why}"
    );
    // Steps under five points each, across a window's end, add up
    // against the least of the versions in force over 30 days.
    let a = judge(None, Version::Ip(&old), None, false, 0);
    let step1 = v4(&[(0x2000_0000, 0x48FF_FFFF)]);
    let b = judge(
        Some(Version::Ip(&old)),
        Version::Ip(&step1),
        Some(a.state),
        false,
        WINDOW - DAY,
    );
    assert_eq!(b.hold, None);
    let step2 = v4(&[(0x2000_0000, 0x51FF_FFFF)]);
    let c = judge(
        Some(Version::Ip(&step1)),
        Version::Ip(&step2),
        Some(b.state.clone()),
        false,
        WINDOW + DAY,
    );
    assert!(matches!(c.hold, Some(Hold::V4Coverage { .. })), "{c:?}");
    // Thirty days after the step, it's the base.
    let d = judge(
        Some(Version::Ip(&step1)),
        Version::Ip(&step2),
        Some(b.state),
        false,
        2 * WINDOW,
    );
    assert_eq!(d.hold, None, "{d:?}");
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
    // Each step drops 40%; the second leaves less than half of the
    // window's sample.
    let base = hashes(0..1000);
    let one = hashes(400..1000);
    let a = judge(Some(content(&base)), content(&one), None, false, 0);
    assert_eq!(a.hold, None);
    let two = hashes(640..1000);
    let b = judge(
        Some(content(&one)),
        content(&two),
        Some(a.state.clone()),
        false,
        DAY,
    );
    let Some(Hold::Drift { pct }) = b.hold else {
        panic!("{b:?}");
    };
    assert!(pct > 50, "{pct}");
    assert!(
        b.hold
            .unwrap()
            .to_string()
            .starts_with("updates in the last 30 days have dropped")
    );
    // Thirty days on, the version applied then counts; once it's
    // older than that and another took its place, it doesn't.
    let c = judge(
        Some(content(&one)),
        content(&two),
        Some(a.state.clone()),
        false,
        WINDOW - DAY,
    );
    assert!(matches!(c.hold, Some(Hold::Drift { .. })), "{c:?}");
    let d = judge(
        Some(content(&one)),
        content(&two),
        Some(a.state),
        false,
        WINDOW + DAY,
    );
    assert_eq!(d.hold, None, "{d:?}");
}

/// A version waits when it lacks more than half of any kept sample,
/// whatever its size.
#[test]
fn samples_keep_the_earlier_entries() {
    let base = hashes(0..2000);
    let a = judge(None, content(&base), None, false, 0);
    assert_eq!(a.hold, None);
    let grown = hashes(0..20_000);
    let b = judge(
        Some(content(&base)),
        content(&grown),
        Some(a.state),
        false,
        28 * DAY,
    );
    assert_eq!(b.hold, None, "{b:?}");
    let more = hashes(0..200_000);
    let c = judge(
        Some(content(&grown)),
        content(&more),
        Some(b.state),
        false,
        29 * DAY,
    );
    assert_eq!(c.hold, None, "{c:?}");
    let without = hashes(2000..200_000);
    let d = judge(
        Some(content(&more)),
        content(&without),
        Some(c.state),
        false,
        31 * DAY,
    );
    assert!(matches!(d.hold, Some(Hold::Drift { pct: 100 })), "{d:?}");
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
    let kept = State::decode(&v.state.encode()).expect("finite and whole");
    assert_eq!(kept, v.state);
    // Dropping that family again stops blocking all the applied version
    // blocked in it: that waits.
    let w = judge(
        Some(Version::Ip(&both)),
        Version::Ip(&v4_only),
        Some(kept),
        false,
        DAY,
    );
    assert_eq!(w.hold, Some(Hold::Unblocks { pct: 100 }), "{w:?}");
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
    let b = judge(
        Some(content(&s1)),
        content(&s2),
        Some(a.state.clone()),
        true,
        DAY,
    );
    assert!(b.floor_growth);
    assert!(matches!(b.hold, Some(Hold::FloorGrowth { n: 30, of: 100 })));
    let c = judge(
        Some(content(&s1)),
        content(&s2),
        Some(a.state),
        true,
        WINDOW + DAY,
    );
    assert!(c.floor_growth, "{c:?}");
    // After an applied version that held nothing, any entry it gains
    // takes the password; a list outside the floor applies.
    let v = judge(Some(content(&[])), content(&hashes(0..3)), None, true, 0);
    assert!(v.floor_growth);
    assert_eq!(v.hold, Some(Hold::FloorGrowth { n: 3, of: 0 }));
    let v = judge(Some(content(&[])), content(&hashes(0..3)), None, false, 0);
    assert_eq!((v.hold, v.floor_growth), (None, false));
}

#[test]
fn state_round_trips_and_rejects_damage() {
    let ip = v4(&[(P, P + 4095), (P + 10_000, P + 10_010)]);
    let opened = judge(None, Version::Ip(&ip), None, false, 42).state;
    assert!(matches!(
        &opened.kept[0].sample,
        Sample::Ip { v4, v4_ranges, .. } if !v4.is_empty() && !v4_ranges.is_empty()
    ));
    let mut s = State {
        added: 0.2,
        carried_added: 0.4,
        ..opened
    };
    s.kept.push(Kept {
        at: 99,
        v4_share: 0.1,
        v6_share: 0.0,
        sample: Sample::Content(hashes(0..3)),
    });
    assert_eq!(State::decode(&s.encode()), Some(s.clone()));
    assert_eq!(State::decode(&[]), None);
    let mut bad = s.encode();
    bad[0] = 9;
    assert_eq!(State::decode(&bad), None);
    let mut nan = s.encode();
    nan[9..17].copy_from_slice(&f64::NAN.to_le_bytes());
    assert_eq!(State::decode(&nan), None);
    let whole = s.encode();
    for cut in [20, whole.len() - 1] {
        assert_eq!(State::decode(&whole[..cut]), None, "{cut}");
    }
    let mut longer = whole.clone();
    longer.push(0);
    assert_eq!(State::decode(&longer), None);
    // Whatever is kept is finite.
    let huge = State {
        added: f64::INFINITY,
        ..s
    };
    assert_eq!(State::decode(&huge.encode()).unwrap().added, MAX_KEPT);
}

/// Accepting a held version keeps the samples it holds enough of: a
/// later version is judged against them.
#[test]
fn accepted_version_keeps_the_samples() {
    let v0 = hashes(0..1000);
    let a = judge(None, content(&v0), None, false, 0);
    let v1 = hashes(0..12_000);
    let b = judge(
        Some(content(&v0)),
        content(&v1),
        Some(a.state.clone()),
        false,
        DAY,
    );
    assert!(matches!(b.hold, Some(Hold::Grew { .. })), "{b:?}");
    let kept = accepted_seeded(
        Some(a.state),
        Some(content(&v0)),
        content(&v1),
        2 * DAY,
        SEED,
    );
    assert_eq!(kept.since, 2 * DAY);
    assert_eq!(
        kept.kept.len(),
        2,
        "the earlier sample and the accepted one's"
    );
    let v2 = hashes(1000..12_000);
    let c = judge(Some(content(&v1)), content(&v2), Some(kept), false, 3 * DAY);
    assert_eq!(c.hold, Some(Hold::Drift { pct: 100 }), "{c:?}");
    // A sample the accepted version lacks most of isn't kept.
    let v3 = hashes(5000..5100);
    let fresh = accepted_seeded(
        Some(c.state),
        Some(content(&v2)),
        content(&v3),
        4 * DAY,
        SEED,
    );
    assert_eq!(fresh.kept.len(), 1);
}

/// Accepting samples the version in force first, when it has none and
/// one is due.
#[test]
fn accept_samples_the_version_in_force() {
    const HOUR: i64 = 3600;
    let v0 = hashes(0..200);
    let a = judge(None, content(&v0), None, false, 0);
    let v1: Vec<[u8; 20]> = [hashes(0..100), hashes(1000..1200)].concat();
    let b = judge(Some(content(&v0)), content(&v1), Some(a.state), false, HOUR);
    assert_eq!(b.hold, None, "{b:?}");
    assert!(!b.state.applied_sampled);
    // A version that only grows, held at ten days and accepted.
    let v2: Vec<[u8; 20]> = [hashes(0..100), hashes(1000..1200), hashes(5000..9000)].concat();
    let held = judge(
        Some(content(&v1)),
        content(&v2),
        Some(b.state.clone()),
        false,
        10 * DAY,
    );
    assert!(matches!(held.hold, Some(Hold::Grew { .. })), "{held:?}");
    let acc = accepted_seeded(
        Some(b.state),
        Some(content(&v1)),
        content(&v2),
        10 * DAY,
        SEED,
    );
    let v3: Vec<[u8; 20]> = [hashes(0..100), hashes(5000..9000)].concat();
    let c = judge(
        Some(content(&v2)),
        content(&v3),
        Some(acc),
        false,
        10 * DAY + HOUR,
    );
    assert!(matches!(c.hold, Some(Hold::Drift { .. })), "{c:?}");
}

/// An accept samples the accepted version only when one is due, so a run
/// of accepts keeps the oldest samples inside the window.
#[test]
fn accepts_keep_the_window_samples() {
    let mut applied = hashes(0..20);
    let mut state = judge(None, content(&applied), None, false, 0).state;
    let mut now = 0;
    for i in 0..60u32 {
        now += KEEP_EVERY;
        let next = hashes(0..21 + i);
        let v = judge(
            Some(content(&applied)),
            content(&next),
            Some(state),
            false,
            now,
        );
        assert_eq!(v.hold, None, "{v:?}");
        state = v.state;
        applied = next;
    }
    assert_eq!(state.kept.len(), 61);
    let oldest = state.kept[0].at;
    for i in 0..5u32 {
        now += 60;
        let next = hashes(0..100 + i);
        state = accepted_seeded(
            Some(state),
            Some(content(&applied)),
            content(&next),
            now,
            SEED,
        );
        applied = next;
    }
    assert_eq!(state.kept[0].at, oldest);
    assert!(!state.applied_sampled);
}

/// A version applied soon after a sample gets one of its own once it has
/// been in force for KEEP_EVERY, and later versions are judged against it.
#[test]
fn a_long_lived_version_is_sampled() {
    const HOUR: i64 = 3600;
    let v0 = hashes(0..1000);
    let a = judge(None, content(&v0), None, false, 0);
    let v1: Vec<[u8; 20]> = [hashes(0..500), hashes(10_000..19_500)].concat();
    let b = judge(Some(content(&v0)), content(&v1), Some(a.state), false, HOUR);
    assert_eq!(b.hold, None, "{b:?}");
    assert!(!b.state.applied_sampled);
    let v2: Vec<[u8; 20]> = [
        hashes(0..500),
        hashes(10_000..19_500),
        hashes(100_000..190_000),
    ]
    .concat();
    let c = judge(
        Some(content(&v1)),
        content(&v2),
        Some(b.state),
        false,
        5 * DAY,
    );
    assert_eq!(c.hold, None, "{c:?}");
    assert_eq!(
        c.state.kept.len(),
        2,
        "{:?}",
        c.state.kept.iter().map(|k| k.at).collect::<Vec<_>>()
    );
    let v3: Vec<[u8; 20]> = [hashes(0..500), hashes(100_000..190_000)].concat();
    let d = judge(
        Some(content(&v2)),
        content(&v3),
        Some(c.state),
        false,
        5 * DAY + HOUR,
    );
    assert!(matches!(d.hold, Some(Hold::Drift { .. })), "{d:?}");
}

/// Times out of range read as a new window; a sample dated past the
/// present counts as taken at the present.
#[test]
fn odd_times_are_bounded() {
    let v0 = hashes(0..100);
    let mut a = judge(None, content(&v0), None, false, 0).state;
    a.since = i64::MIN;
    a.kept[0].at = i64::MAX;
    let v = judge(
        Some(content(&v0)),
        content(&hashes(0..90)),
        Some(a),
        false,
        DAY,
    );
    assert_eq!(v.hold, None, "{v:?}");
    assert_eq!(v.state.since, DAY);
    assert!(v.state.kept.iter().all(|k| k.at <= DAY));
}

/// Samples cover the last WINDOW and the version in force when it began;
/// versions closer together than KEEP_EVERY leave one.
#[test]
fn samples_cover_the_window() {
    let mut state = judge(None, content(&hashes(0..10)), None, false, 0).state;
    let mut applied = hashes(0..10);
    for (i, at) in [DAY, DAY + 3600, 2 * DAY, WINDOW + 3 * DAY]
        .into_iter()
        .enumerate()
    {
        let next = hashes(0..11 + i as u32);
        let v = judge(
            Some(content(&applied)),
            content(&next),
            Some(state),
            false,
            at,
        );
        assert_eq!(v.hold, None);
        state = v.state;
        applied = next;
    }
    let at: Vec<i64> = state.kept.iter().map(|k| k.at).collect();
    assert_eq!(at, vec![2 * DAY, WINDOW + 3 * DAY]);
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
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
    /// A content version waits exactly when it drops more than half of
    /// the applied entries or grows past tenfold, by an oracle that
    /// compares the sets.
    #[test]
    fn content_gate_follows_the_sets(old in hash_set(), new in hash_set()) {
        let dropped = old.iter().filter(|h| !new.contains(h)).count();
        let expect = dropped * 2 > old.len() || new.len() > old.len() * 10;
        let v = judge(Some(content(&old)), content(&new), None, false, 0);
        prop_assert_eq!(v.hold.is_some(), expect, "{:?}", v.hold);
    }

    /// An IP version that stops covering more than half of the applied
    /// addresses, or covers past tenfold as many, waits; one that drops
    /// nothing and grows less applies. By an oracle that counts
    /// addresses.
    #[test]
    fn ip_gate_follows_the_addresses(old in range_set(), new in range_set(), seed in any::<u64>()) {
        let (a, b) = (addresses(&old), addresses(&new));
        let dropped = a.difference(&b).count();
        let v = judge_seeded(Some(Version::Ip(&v4(&old))), Version::Ip(&v4(&new)), None, false, 0, seed);
        if dropped * 2 > a.len() || b.len() > a.len() * 10 {
            prop_assert!(v.hold.is_some());
        }
        if dropped == 0 && b.len() <= a.len() * 10 {
            prop_assert!(v.hold.is_none(), "{:?}", v.hold);
        }
    }

    /// Whatever versions arrive, at whatever times, and whichever held
    /// ones you accept, no version a refresh applies keeps less than half
    /// of a version in force for at least KEEP_EVERY at any time over the
    /// 30 days that lead up to it, unless an accept since then kept less
    /// than half of that version. A version of up to SAMPLE entries is
    /// sampled whole, so that holds exactly; a larger one is sampled, so
    /// the bounds there are three tenths, and six tenths for the accepts.
    #[test]
    fn window_keeps_half_of_baseline(
        steps in proptest::collection::vec(
            (
                prop_oneof![3 => 1i64..12, 2 => 12i64..480],
                30u64..100,
                0u32..120,
                any::<bool>(),
                any::<u64>(),
                prop_oneof![4 => Just(0u32), 1 => 300u32..700],
            ),
            1..60,
        ),
        seed in any::<u64>(),
    ) {
        const HOUR: i64 = 3600;
        let first = hashes(0..40);
        let mut applied = first.clone();
        let mut state = Some(judge(None, content(&first), None, false, 0).state);
        let mut fresh = 1_000_000u32;
        // Each applied version, when it applied, and whether an accept
        // applied it.
        let mut history: Vec<(i64, Vec<[u8; 20]>, bool)> = vec![(0, first, false)];
        let mut now = 0;
        for (n, (hours, keep_pct, add, accept, pick, big)) in steps.into_iter().enumerate() {
            now += hours * HOUR;
            let mut next: Vec<[u8; 20]> = applied
                .iter()
                .enumerate()
                .filter(|(i, _)| (pick.wrapping_mul(*i as u64 + 1).rotate_left(17) % 100) < keep_pct)
                .map(|(_, h)| *h)
                .collect();
            let grow = add + big;
            next.extend(hashes(fresh..fresh + grow));
            fresh += grow;
            next.sort_unstable();
            if next.is_empty() {
                continue;
            }
            let seed = seed.wrapping_add(n as u64);
            let v = judge_seeded(Some(content(&applied)), content(&next), state.clone(), false, now, seed);
            if v.hold.is_none() {
                state = Some(v.state);
            } else if accept {
                state = Some(accepted_seeded(state, Some(content(&applied)), content(&next), now, seed));
            } else {
                continue;
            }
            history.push((now, next.clone(), v.hold.is_some()));
            applied = next;
        }
        let kept_of = |v: &[[u8; 20]], u: &[[u8; 20]]| u.iter().filter(|h| v.binary_search(h).is_ok()).count();
        for (j, (t, version, by_accept)) in history.iter().enumerate() {
            if *by_accept {
                continue;
            }
            for (i, (from, earlier, _)) in history[..j].iter().enumerate() {
                let until = history[i + 1].0;
                if until - from < KEEP_EVERY || until <= t - WINDOW {
                    continue;
                }
                let small = earlier.len() <= SAMPLE;
                // An accept since then that kept less than half of it.
                let released = history[i + 1..j].iter().any(|(_, a, acc)| {
                    *acc && {
                        let k = kept_of(a, earlier);
                        if small { k * 2 < earlier.len() } else { k * 10 < earlier.len() * 6 }
                    }
                });
                if released {
                    continue;
                }
                let kept = kept_of(version, earlier);
                if small {
                    prop_assert!(kept * 2 >= earlier.len(), "at {t}: kept {kept} of {}", earlier.len());
                } else {
                    prop_assert!(kept * 10 >= earlier.len() * 3, "at {t}: kept {kept} of {}", earlier.len());
                }
            }
        }
    }
}

/// How a version read, against how the applied one did.
#[test]
fn reading_is_judged_against_the_applied_version() {
    let c = |lines, invalid, truncated| ListCounts {
        lines,
        invalid,
        truncated,
    };
    let whole = c(100, 0, 0);
    // The first version applies.
    for next in [whole, c(100, 90, 0), c(100, 0, 7)] {
        assert_eq!(judge_reading(None, next), None);
    }
    assert_eq!(
        judge_reading(Some(whole), c(100, 0, 7)),
        Some(Hold::Cut { n: 7 })
    );
    // Cut before too: it applies, as the applied one did.
    assert_eq!(judge_reading(Some(c(100, 0, 3)), c(100, 0, 7)), None);
    let held = |pct, from| {
        Some(Hold::Unreadable {
            pct,
            from: Some(from),
        })
    };
    for (from, to, want) in [
        (0, 10, None),
        (0, 11, held(11, 0)),
        (5, 11, held(11, 5)),
        (6, 12, None),
        (40, 80, None),
        (40, 81, held(81, 40)),
        (50, 20, None),
    ] {
        assert_eq!(
            judge_reading(Some(c(100, from, 0)), c(100, to, 0)),
            want,
            "{from} {to}"
        );
    }
    assert_eq!(judge_reading(Some(c(0, 0, 0)), c(0, 0, 0)), None);
    // Without the applied version's counts, no figure is made up for it.
    let hold = judge_reading(Some(ListCounts::default()), c(100, 11, 0)).unwrap();
    assert_eq!(hold.to_string(), "11% of its lines couldn't be read");
    let hold = judge_reading(Some(whole), c(100, 11, 0)).unwrap();
    assert!(hold.to_string().ends_with("read, up from 0%"), "{hold}");
}

/// The counts in a reason are grouped.
#[test]
fn reasons_group_their_digits() {
    for (n, want) in [
        (0, "0"),
        (999, "999"),
        (1000, "1,000"),
        (1_234_567, "1,234,567"),
    ] {
        assert_eq!(thousands(n), want);
    }
    assert_eq!(
        Hold::Cut { n: 12_345 }.to_string(),
        "it's too long: 12,345 entries past the 4,000,000 a list can hold"
    );
}
