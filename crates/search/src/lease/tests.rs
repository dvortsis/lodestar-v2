use std::collections::HashSet;
use std::time::{Duration, Instant};

use proptest::prelude::*;

use super::*;
use crate::testing::{append, append_files, delete, hot_index, index_with, slow, tripwire};

const NOW: i64 = 1_700_000_100;

fn lease(index: &Arc<SearchIndex>, q: &str, sort: Sort) -> Lease {
    let node = crate::parse(q).unwrap();
    Lease::new(index.clone(), &node, NOW, sort, &CancelToken::new()).unwrap()
}

fn ids(page: &Page) -> Vec<u64> {
    page.hits.iter().map(|h| h.id).collect()
}

/// Every hit, a cursor page at a time; `between` runs after each page.
fn scroll(l: &Lease, size: usize, mut between: impl FnMut(usize)) -> Vec<u64> {
    let cancel = CancelToken::new();
    let mut out = Vec::new();
    let mut page = l.page(Start::Offset(0), size, &cancel).unwrap();
    let mut n = 0;
    loop {
        out.extend(ids(&page));
        between(n);
        n += 1;
        let Some(next) = page.next else { break };
        assert!(l.fits(&next));
        page = l.page(Start::After(next), size, &cancel).unwrap();
        assert!(n < 100_000, "paging doesn't end");
    }
    out
}

/// Every hit, an offset page at a time.
fn by_offset(l: &Lease, size: usize) -> Vec<u64> {
    let cancel = CancelToken::new();
    let mut out = Vec::new();
    loop {
        let page = l.page(Start::Offset(out.len()), size, &cancel).unwrap();
        let more = page.next.is_some();
        out.extend(ids(&page));
        if !more {
            return out;
        }
    }
}

const SORTS: [Sort; 7] = [
    Sort::Relevance,
    Sort::Discovered { desc: true },
    Sort::Discovered { desc: false },
    Sort::Size { desc: true },
    Sort::Size { desc: false },
    Sort::Files { desc: true },
    Sort::Files { desc: false },
];

/// Plain relevance (a browse, a fielded word), two-phase relevance
/// (unfielded words) and filters.
const QUERIES: [&str; 5] = [
    "",
    "common",
    "name:half",
    "half size:>1100",
    "common -recent",
];

#[test]
fn paging_through_a_lease_while_commits_land_has_no_duplicates_or_gaps() {
    let n = 1_500;
    for q in QUERIES {
        for sort in SORTS {
            let (index, _) = index_with(n, 4);
            let index = Arc::new(index);
            let mut next_id = n + 1;
            let mut deleted = HashSet::new();
            let l = lease(&index, q, sort);
            let want = by_offset(&l, 500);
            assert_eq!(want.len(), l.total().value, "{q} {sort:?}");
            // Pages of 37 (not a divisor of the 200-candidate windows),
            // with torrents added and deleted between them.
            let got = scroll(&l, 37, |page| {
                if page % 3 == 0 {
                    append(&index, next_id..next_id + 40, n);
                    next_id += 40;
                }
                if page % 4 == 1 {
                    let ids: Vec<u64> = (1..=n).filter(|id| id % 13 == page as u64 % 13).collect();
                    deleted.extend(ids.iter().copied());
                    delete(&index, ids);
                }
            });
            let unique: HashSet<u64> = got.iter().copied().collect();
            assert_eq!(unique.len(), got.len(), "{q} {sort:?}: a duplicate");
            // The same hits in the same order as offset paging before
            // anything changed: nothing skipped, nothing moved.
            assert_eq!(got, want, "{q} {sort:?}");
            assert_eq!(l.total().value, want.len(), "{q} {sort:?}: the total moved");
            // And a new lease sees the changes.
            let fresh = lease(&index, "", Sort::Relevance);
            let alive = (next_id - 1) as usize - deleted.len();
            assert_eq!(fresh.total().value, alive, "{q} {sort:?}");
        }
    }
}

#[test]
fn offset_pages_and_cursor_pages_agree_at_every_size() {
    let (index, _) = index_with(700, 3);
    let index = Arc::new(index);
    for q in ["common", "", "half"] {
        for sort in [Sort::Relevance, Sort::Size { desc: false }] {
            let l = lease(&index, q, sort);
            let all = by_offset(&l, 1_000);
            for size in [1, 7, 50, 199, 200, 201] {
                assert_eq!(
                    scroll(&l, size, |_| {}),
                    all,
                    "{q} {sort:?} pages of {size}"
                );
                assert_eq!(by_offset(&l, size), all, "{q} {sort:?} offsets of {size}");
            }
        }
    }
}

#[test]
fn two_phase_order_is_exact_within_each_window() {
    // Within a window of 200 phase-1 candidates, hits come in re-ranked
    // order; the windows themselves come in phase-1 order.
    let (index, _) = index_with(900, 2);
    let index = Arc::new(index);
    let l = lease(&index, "common", Sort::Relevance);
    assert!(matches!(l.mode(), Mode::TwoPhase));
    let cancel = CancelToken::new();
    let page = l.page(Start::Offset(0), 200, &cancel).unwrap();
    let scores: Vec<f32> = page.hits.iter().map(|h| h.score).collect();
    assert!(scores.windows(2).all(|w| w[0] >= w[1]), "{scores:?}");
    let page = l.page(Start::Offset(200), 200, &cancel).unwrap();
    let scores: Vec<f32> = page.hits.iter().map(|h| h.score).collect();
    assert!(scores.windows(2).all(|w| w[0] >= w[1]), "{scores:?}");
}

#[test]
fn a_swap_of_the_indexes_never_invalidates_a_lease() {
    // The lease holds its index; dropping every other handle (as a swap
    // does) leaves it working and the index alive.
    let (index, _) = index_with(300, 2);
    let index = Arc::new(index);
    let holders = index.holders();
    let l = lease(&index, "", Sort::Relevance);
    let want = by_offset(&l, 1_000);
    drop(index);
    assert!(holders.strong_count() > 0, "the lease keeps the index");
    assert_eq!(scroll(&l, 64, |_| {}), want);
    drop(l);
    assert_eq!(holders.strong_count(), 0);
}

#[test]
fn a_cursor_of_another_mode_is_refused() {
    let (index, _) = index_with(100, 1);
    let index = Arc::new(index);
    let l = lease(&index, "common", Sort::Size { desc: true });
    let wrong = Position::Score {
        score: 1.0,
        addr: DocAddress::new(0, 0),
    };
    assert!(!l.fits(&wrong));
    assert!(matches!(
        l.page(Start::After(wrong), 10, &CancelToken::new()),
        Err(Error::Corrupt(_))
    ));
}

fn slow_lease(index: &Arc<SearchIndex>, sort: Sort, delay: Duration) -> Lease {
    Lease {
        index: index.clone(),
        searcher: index.searcher(),
        node: crate::Node::All,
        compiled: slow(index, delay),
        stemmed: false,
        sort,
        total: Mutex::new(Total {
            value: 0,
            approx: true,
        }),
        groups: Mutex::new(None),
        first: Mutex::new(None),
        piece: u32::MAX,
        now: 0,
        utc_offset: 0,
        regex_bytes: 0,
        regex_deadline: None,
    }
}

#[test]
fn a_cancelled_search_stops_early() {
    // Cancelled on the 1,000th of 50,000 documents, a page stops within
    // one check interval per segment scanned, whatever the clock does.
    let (index, _) = index_with(50_000, 2);
    let index = Arc::new(index);
    let after_field = Position::Field {
        present: true,
        key: u64::MAX,
        addr: DocAddress::new(0, 0),
    };
    let cases: [(Sort, Start); 3] = [
        (Sort::Relevance, Start::Offset(0)),
        (Sort::Size { desc: true }, Start::Offset(0)),
        (Sort::Size { desc: true }, Start::After(after_field)),
    ];
    for (sort, start) in cases {
        let cancel = CancelToken::new();
        let (compiled, visits) = tripwire(1_000, &cancel);
        let l = Lease {
            compiled,
            ..slow_lease(&index, sort, Duration::ZERO)
        };
        let r = l.page(start, 50, &cancel);
        assert!(
            matches!(r, Err(Error::Cancelled)),
            "{sort:?} {start:?}: {r:?}"
        );
        let went = visits.load(std::sync::atomic::Ordering::Relaxed);
        let bound = 1_000 + l.searcher.segment_readers().len() * CHECK_EVERY as usize;
        assert!(bound < 50_000, "the bound means something: {bound}");
        assert!(
            went <= bound,
            "{sort:?} {start:?}: visited {went} of 50,000, bound {bound}"
        );
        // Cancelled before it starts, it does nothing.
        let done = CancelToken::new();
        done.cancel();
        assert!(matches!(l.page(start, 50, &done), Err(Error::Cancelled)));
    }
}

#[test]
fn the_exact_count_on_demand_is_true_and_kept_or_gives_way_to_the_budget() {
    let (index, names) = index_with(3_000, 3);
    let index = Arc::new(index);
    let l = lease(&index, "half", Sort::Relevance);
    // Pretend the count was estimated.
    *lock(&l.total) = Total {
        value: 1,
        approx: true,
    };
    let t = l.exact_total(&CancelToken::new()).unwrap();
    let want = names.iter().filter(|n| n.contains("Half")).count();
    assert_eq!(
        t,
        Total {
            value: want,
            approx: false
        }
    );
    assert_eq!(l.total(), t, "kept for later pages");
    // Out of time, the estimate stands; cancelled, it's an error.
    // 20,000 documents at 50 µs each: a second for all of them.
    let (big, _) = index_with(20_000, 1);
    let big = Arc::new(big);
    let slowly = slow_lease(&big, Sort::Relevance, Duration::from_micros(50));
    let t = slowly
        .exact_total_within(&CancelToken::new(), Duration::from_millis(20))
        .unwrap();
    assert!(t.approx);
    // Cancelled on the 1,000th document (a tripwire, not a timer), the
    // count stops with the error and keeps the estimate.
    let cancel = CancelToken::new();
    let (compiled, visits) = tripwire(1_000, &cancel);
    let tripped = Lease {
        compiled,
        ..slow_lease(&big, Sort::Relevance, Duration::ZERO)
    };
    let r = tripped.exact_total(&cancel);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    assert!(visits.load(std::sync::atomic::Ordering::Relaxed) < 20_000);
    assert!(tripped.total().approx);
}

fn tiny(ttl_ms: u64, max_leases: usize, per_client: usize) -> Leases {
    Leases::new(LeaseConfig {
        ttl: Duration::from_millis(ttl_ms),
        max_age: Duration::from_secs(3600),
        max_leases,
        per_client,
        ..LeaseConfig::default()
    })
}

#[test]
fn leases_expire_after_their_last_use() {
    // On an explicit clock: sleeps are too coarse on a loaded runner.
    let (index, _) = index_with(10, 1);
    let index = Arc::new(index);
    let ms = |n: u64| Duration::from_millis(n);
    let t0 = Instant::now();
    let leases = tiny(150, 10, 10);
    let id = leases.insert_at(Arc::new(lease(&index, "", Sort::Relevance)), 1, t0);
    // Used within the ttl, again and again: still there, past one ttl.
    for k in 1..=4 {
        leases.get_at(&id, 1, t0 + ms(100 * k)).unwrap();
    }
    // 149 ms after the last use it's there; 150 ms after, it's gone.
    leases.get_at(&id, 1, t0 + ms(549)).unwrap();
    let gone = t0 + ms(549 + 150);
    assert!(matches!(
        leases.get_at(&id, 1, gone),
        Err(Error::LeaseExpired)
    ));
    assert_eq!(leases.sweep_at(gone), 0);
    // And at most `max_age` after it was taken, however busy.
    let aged = Leases::new(LeaseConfig {
        max_age: ms(100),
        ..LeaseConfig::default()
    });
    let id = aged.insert_at(Arc::new(lease(&index, "", Sort::Relevance)), 1, t0);
    aged.get_at(&id, 1, t0 + ms(40)).unwrap();
    aged.get_at(&id, 1, t0 + ms(99)).unwrap();
    assert!(matches!(
        aged.get_at(&id, 1, t0 + ms(100)),
        Err(Error::LeaseExpired)
    ));
    // A sweep drops the expired, not the live.
    let live = aged.insert_at(
        Arc::new(lease(&index, "", Sort::Relevance)),
        1,
        t0 + ms(100),
    );
    assert_eq!(aged.sweep_at(t0 + ms(150)), 1);
    aged.get_at(&live, 1, t0 + ms(150)).unwrap();
}

#[test]
fn unknown_and_other_clients_leases_are_expired() {
    let (index, _) = index_with(10, 1);
    let leases = Leases::default();
    let id = leases.insert(Arc::new(lease(&Arc::new(index), "", Sort::Relevance)), 7);
    assert!(matches!(
        leases.get(&LeaseId([0; 16]), 7),
        Err(Error::LeaseExpired)
    ));
    assert!(matches!(leases.get(&id, 8), Err(Error::LeaseExpired)));
    // Someone else asking doesn't evict it.
    leases.get(&id, 7).unwrap();
}

#[test]
fn past_the_caps_the_least_recently_used_go() {
    let (index, _) = index_with(10, 1);
    let index = Arc::new(index);
    let new = || Arc::new(lease(&index, "", Sort::Relevance));
    let t0 = Instant::now();
    let at = |n: u64| t0 + Duration::from_millis(n);
    // Per client: 3.
    let leases = tiny(60_000, 100, 3);
    let a: Vec<LeaseId> = (0..3).map(|k| leases.insert_at(new(), 1, at(k))).collect();
    leases.get_at(&a[0], 1, at(10)).unwrap(); // a[1] is now the least recent
    let other = leases.insert_at(new(), 2, at(11));
    leases.insert_at(new(), 1, at(12));
    assert!(matches!(
        leases.get_at(&a[1], 1, at(13)),
        Err(Error::LeaseExpired)
    ));
    for id in [a[0], a[2]] {
        leases.get_at(&id, 1, at(14)).unwrap();
    }
    leases.get_at(&other, 2, at(14)).unwrap();
    assert_eq!(leases.len(), 4);
    // In all: 4.
    let leases = tiny(60_000, 4, 100);
    let ids: Vec<LeaseId> = (0..4).map(|c| leases.insert_at(new(), c, at(c))).collect();
    leases.insert_at(new(), 9, at(5));
    assert_eq!(leases.len(), 4);
    assert!(matches!(
        leases.get_at(&ids[0], 0, at(6)),
        Err(Error::LeaseExpired)
    ));
    leases.get_at(&ids[1], 1, at(6)).unwrap();
}

#[test]
fn lease_ids_are_distinct() {
    let leases = Leases::default();
    let ids: HashSet<LeaseId> = (0..10_000).map(|_| leases.new_id()).collect();
    assert_eq!(ids.len(), 10_000);
    assert!(!ids.contains(&LeaseId([0; 16])));
}

fn mark(n: u64) -> Mark {
    Mark {
        served: n,
        position: Position::Field {
            present: true,
            key: n,
            addr: tantivy::DocAddress::new(0, n as u32),
        },
        collapse: n % 2 == 1,
    }
}

/// A distinct step for each `n`, as the caller's CSPRNG would draw.
fn step(n: u64) -> StepId {
    let mut s = [0xa5; 16];
    s[..8].copy_from_slice(&n.to_le_bytes());
    StepId(s)
}

/// A key's cursor's steps: each kept under its own id in its lease,
/// read back only by the lease's client, and only while the lease is.
#[test]
fn steps_are_kept_in_their_lease_for_its_client_only() {
    let (index, _) = index_with(10, 1);
    let index = Arc::new(index);
    let new = || Arc::new(lease(&index, "", Sort::Relevance));
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    let leases = tiny(150, 10, 10);
    let id = leases.insert_remembering_at(new(), 1, mark(1), step(1), t0);
    let second = leases
        .remember_at(&id, 1, mark(2), step(2), ms(10))
        .unwrap();
    assert_eq!(second, step(2));
    assert_eq!(
        leases.recall_at(&id, &step(1), 1, ms(20)).unwrap().1,
        mark(1)
    );
    assert_eq!(
        leases.recall_at(&id, &second, 1, ms(20)).unwrap().1,
        mark(2)
    );
    // Another client, an unknown step or lease, read as expired, and
    // remembering in another client's lease is refused.
    let expired = |r: Result<(Arc<Lease>, Mark)>| matches!(r, Err(Error::LeaseExpired));
    assert!(expired(leases.recall_at(&id, &step(1), 2, ms(30))));
    assert!(expired(leases.recall_at(&id, &step(9), 1, ms(30))));
    assert!(expired(leases.recall_at(
        &LeaseId([0; 16]),
        &step(1),
        1,
        ms(30)
    )));
    assert!(matches!(
        leases.remember_at(&id, 2, mark(3), step(3), ms(30)),
        Err(Error::LeaseExpired)
    ));
    // A step from another lease of the same client isn't this one's.
    let other = leases.insert_remembering_at(new(), 1, mark(4), step(4), ms(30));
    assert!(expired(leases.recall_at(&id, &step(4), 1, ms(40))));
    assert!(expired(leases.recall_at(&other, &step(1), 1, ms(40))));
    // Recalling refreshes the lease; its steps go with it.
    leases.recall_at(&id, &step(1), 1, ms(170)).unwrap();
    assert!(expired(leases.recall_at(&id, &step(1), 1, ms(320))));
    assert!(expired(leases.recall_at(&id, &second, 1, ms(320))));
    assert!(matches!(
        leases.remember_at(&id, 1, mark(5), step(5), ms(320)),
        Err(Error::LeaseExpired)
    ));
}

/// A lease keeps [`STEPS_PER_LEASE`] steps: past it the least recently
/// used goes, and a step is at most 64 bytes.
#[test]
fn a_lease_keeps_its_most_recently_used_steps() {
    let (index, _) = index_with(10, 1);
    let leases = Leases::default();
    let id = leases.insert(Arc::new(lease(&Arc::new(index), "", Sort::Relevance)), 1);
    let cap = STEPS_PER_LEASE as u64;
    for n in 0..cap {
        assert_eq!(leases.remember(&id, 1, mark(n), step(n)).unwrap(), step(n));
    }
    // Recalling the oldest makes it the newest: the next new mark
    // pushes out the one after it.
    leases.recall(&id, &step(0), 1).unwrap();
    leases.remember(&id, 1, mark(cap), step(cap)).unwrap();
    assert!(matches!(
        leases.recall(&id, &step(1), 1),
        Err(Error::LeaseExpired)
    ));
    for n in (0..=cap).filter(|&n| n != 1) {
        assert_eq!(leases.recall(&id, &step(n), 1).unwrap().1, mark(n), "{n}");
    }
    assert!(std::mem::size_of::<(StepId, Mark)>() <= 64);
}

/// A page read again keeps no new step: an equal mark gets the step
/// already kept, so reading one page any number of times never pushes
/// out the cursor its reader holds.
#[test]
fn a_page_read_again_keeps_its_step() {
    let (index, _) = index_with(10, 1);
    let leases = Leases::default();
    let id = leases.insert_remembering(
        Arc::new(lease(&Arc::new(index), "", Sort::Relevance)),
        1,
        mark(0),
        step(0),
    );
    let next = leases.remember(&id, 1, mark(1), step(1)).unwrap();
    for n in 0..3 * STEPS_PER_LEASE as u64 {
        leases.recall(&id, &step(0), 1).unwrap();
        assert_eq!(
            leases.remember(&id, 1, mark(1), step(100 + n)).unwrap(),
            next
        );
    }
    assert_eq!(leases.recall(&id, &step(0), 1).unwrap().1, mark(0));
    assert_eq!(leases.recall(&id, &next, 1).unwrap().1, mark(1));
    // A fresh step equal to a kept one replaces it: one step, one mark.
    assert_eq!(leases.remember(&id, 1, mark(7), step(0)).unwrap(), step(0));
    assert_eq!(leases.recall(&id, &step(0), 1).unwrap().1, mark(7));
}

#[derive(Debug, Clone)]
enum Op {
    Page(usize),
    Add(u64),
    Delete(u64),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (1usize..90).prop_map(Op::Page),
        1 => (1u64..120).prop_map(Op::Add),
        1 => (2u64..9).prop_map(Op::Delete),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Random interleavings of commits (adds, deletes) and cursor pages
    /// of random sizes never yield a duplicate or skip an id.
    #[test]
    fn random_commit_and_scroll_interleavings_never_duplicate_or_skip(
        n in 50u64..700,
        q in 0usize..QUERIES.len(),
        sort in 0usize..SORTS.len(),
        ops in proptest::collection::vec(op(), 1..60),
    ) {
        let (index, _) = index_with(n, 3);
        let index = Arc::new(index);
        let l = lease(&index, QUERIES[q], SORTS[sort]);
        let want = by_offset(&l, 500);
        let cancel = CancelToken::new();
        let mut got = Vec::new();
        let mut next = Some(Start::Offset(0));
        let mut next_id = n + 1;
        let mut ops = ops;
        ops.push(Op::Page(25));
        let mut ops = ops.into_iter().cycle();
        while let Some(start) = next {
            match ops.next().unwrap() {
                Op::Page(size) => {
                    let page = l.page(start, size, &cancel).unwrap();
                    got.extend(ids(&page));
                    next = page.next.map(Start::After);
                }
                Op::Add(k) => {
                    append(&index, next_id..next_id + k, n);
                    next_id += k;
                }
                Op::Delete(m) => delete(&index, (1..next_id).filter(|id| id % m == 0)),
            }
        }
        let unique: HashSet<u64> = got.iter().copied().collect();
        prop_assert_eq!(unique.len(), got.len(), "a duplicate");
        prop_assert_eq!(got, want);
    }
}

/// An index of `n` torrents (ids `1..=n`) with swarm stats for four in
/// five of them; the rest were never scraped.
#[test]
fn hot_sorts_page_by_cursor_like_by_offset_with_never_scraped_last() {
    let (index, hot) = hot_index(500);
    for sort in [
        Sort::Seeders { desc: true },
        Sort::Seeders { desc: false },
        Sort::Trackers { desc: true },
    ] {
        let l = lease(&index, "", sort);
        assert!(matches!(l.mode(), Mode::Field(_)));
        let all = by_offset(&l, 1_000);
        assert_eq!(all.len(), 500);
        for size in [1, 7, 50, 201] {
            assert_eq!(scroll(&l, size, |_| {}), all, "{sort:?} pages of {size}");
        }
        let col = match sort {
            Sort::Trackers { .. } => HotCol::Trackers,
            _ => HotCol::Seeders,
        };
        let desc = matches!(
            sort,
            Sort::Seeders { desc: true } | Sort::Trackers { desc: true }
        );
        let values: Vec<u32> = all.iter().map(|&id| hot.get(col, id)).collect();
        let scraped = values.iter().take_while(|v| **v != NEVER).count();
        assert_eq!(scraped, 400, "{sort:?}: never scraped last");
        assert!(values[scraped..].iter().all(|v| *v == NEVER));
        assert!(
            values[..scraped]
                .windows(2)
                .all(|w| if desc { w[0] >= w[1] } else { w[0] <= w[1] }),
            "{sort:?}"
        );
    }
}

#[test]
fn relevance_with_hot_columns_reranks_and_explains() {
    let (index, _) = hot_index(500);
    let l = lease(&index, "common", Sort::Relevance);
    assert!(matches!(l.mode(), Mode::TwoPhase));
    let page = l.page(Start::Offset(0), 50, &CancelToken::new()).unwrap();
    assert_eq!(page.explain.len(), page.hits.len());
    for (h, p) in page.hits.iter().zip(&page.explain) {
        assert_eq!(h.score, p.score);
        assert!(p.seeders >= 1.0 && p.freshness > 0.0);
    }
    assert_eq!(scroll(&l, 37, |_| {}), by_offset(&l, 1_000));
    // Without hot columns or boosts there's no second phase to explain.
    let (plain, _) = index_with(50, 1);
    let l = lease(&Arc::new(plain), "", Sort::Relevance);
    let page = l.page(Start::Offset(0), 10, &CancelToken::new()).unwrap();
    assert!(page.explain.is_empty());
}

/// The checks before any file scan: a stopped token fails the lease.
#[test]
fn cold_file_compilation_preserves_cancellation_and_deadline_errors() {
    let (index, _) = index_with(10, 1);
    let index = Arc::new(index);
    // The exclusion keeps it on the file index (a bare range is the
    // torrent index\'s bucket terms, X-search-files-5).
    let node = crate::parse("file:(size:>0 -zzqxnever)").unwrap();
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(matches!(
        Lease::new(index.clone(), &node, NOW, Sort::Relevance, &cancel),
        Err(Error::Cancelled)
    ));
    let expired = CancelToken::new().with_budget(Duration::ZERO);
    assert!(matches!(
        Lease::new(index, &node, NOW, Sort::Relevance, &expired),
        Err(Error::OutOfTime)
    ));
}

/// A file scan cancelled partway fails the compile with `Cancelled`, not
/// a logged failure and an empty file set, and leaves nothing cached: the same clause
/// compiled again finds every torrent.
#[test]
fn a_file_scan_cancelled_partway_fails_the_compile_and_caches_nothing() {
    let (index, _) = index_with(10, 1);
    // Past the scan's first periodic check, so the cancel lands mid-segment.
    let per = u64::from(crate::cancel::CHECK_EVERY);
    append_files(&index, 1..11, per);
    // The exclusion keeps it on the file index (a bare range is the
    // torrent index\'s bucket terms, X-search-files-5).
    let node = crate::parse("file:(size:>0 -zzqxnever)").unwrap();
    let cancel = CancelToken::new();
    let (trip, visits) = tripwire(100, &cancel);
    // Taken by the scan below; a compile that stopped before its file
    // clause would leave it for the next one on this thread.
    crate::testing::FILE_QUERY.with(|q| *q.borrow_mut() = Some(trip.query));
    // Process-wide: no other test reaches the failure arm, and a stray
    // count could only fail this test, never pass it.
    let failed = &crate::log_events::FILE_SEARCH_FAILED::EVENT;
    let failures = failed.count();
    assert!(matches!(
        index.compile_cancelled(&node, NOW, 0, false, &cancel),
        Err(Error::Cancelled)
    ));
    let seen = visits.load(std::sync::atomic::Ordering::Relaxed);
    assert!((100..=per as usize).contains(&seen), "{seen} files visited");
    // A cancel isn't a failed file search: it isn't logged as one, nor
    // replaced by an empty set (the arm under test).
    assert_eq!(failed.count(), failures);

    // The same clause (so the same cache key), now scanning every file.
    crate::testing::FILE_QUERY.with(|q| *q.borrow_mut() = Some(Box::new(tantivy::query::AllQuery)));
    let fresh = CancelToken::new();
    let compiled = index
        .compile_cancelled(&node, NOW, 0, false, &fresh)
        .unwrap();
    let total = crate::count::total(&index.searcher(), &compiled, &fresh).unwrap();
    assert_eq!(total.value, 10);
}

/// Segments scan in parallel, and their sets are cached only once every
/// one is whole: small segments that finish before a large one is
/// cancelled leave nothing cached either.
#[test]
fn a_cancelled_scan_over_several_segments_caches_no_segment() {
    let (index, _) = index_with(12, 1);
    append_files(&index, 1..3, 10);
    append_files(&index, 3..5, 10);
    let per = u64::from(crate::cancel::CHECK_EVERY);
    append_files(&index, 5..13, per);
    assert_eq!(index.files_searcher().segment_readers().len(), 3);
    // The exclusion keeps it on the file index (a bare range is the
    // torrent index\'s bucket terms, X-search-files-5).
    let node = crate::parse("file:(size:>0 -zzqxnever)").unwrap();
    let cancel = CancelToken::new();
    // The small segments hold 40 files, so the cancel lands in the large one.
    let (trip, _) = tripwire(100, &cancel);
    crate::testing::FILE_QUERY.with(|q| *q.borrow_mut() = Some(trip.query));
    assert!(matches!(
        index.compile_cancelled(&node, NOW, 0, false, &cancel),
        Err(Error::Cancelled)
    ));
    assert_eq!(index.cache_usage().file_set_entries, 0);

    crate::testing::FILE_QUERY.with(|q| *q.borrow_mut() = Some(Box::new(tantivy::query::AllQuery)));
    let fresh = CancelToken::new();
    let compiled = index
        .compile_cancelled(&node, NOW, 0, false, &fresh)
        .unwrap();
    let total = crate::count::total(&index.searcher(), &compiled, &fresh).unwrap();
    assert_eq!(total.value, 12);
    assert_eq!(index.cache_usage().file_set_entries, 3);
}

/// The stem fallback's `/…/` clauses are the exact pass's: once the
/// exact pass verified, a wide pass compiled after the search's regex
/// budget ran out still reads the whole answer, never a partial one.
#[test]
fn the_stem_fallback_reuses_the_exact_passes_regex_clauses() {
    let (index, _) = index_with(300, 4);
    let node = crate::query::parse(r"/\brare\b/").unwrap();
    let searcher = index.searcher();
    let fresh = CancelToken::new();
    let exact = index.compile_at(&node, 0, 0, false, &fresh, None).unwrap();
    crate::regex_verify::seal(exact.query.as_ref(), &searcher, &fresh).unwrap();
    let whole = count::total(&searcher, &exact, &fresh).unwrap().value;
    assert!(whole > 0 && !crate::regex_verify::stopped(&exact));
    // A token whose regex budget is spent, as after a slow exact pass.
    let spent = CancelToken::new();
    spent.regex_deadline(Duration::ZERO);
    let shared = crate::regex_verify::Shared::of(exact.query.as_ref());
    let how = index::How {
        regex: Some(&shared),
        ..index::How::default()
    };
    let wide = index
        .compile_shared(&node, 0, 0, true, &spent, None, how)
        .unwrap();
    crate::regex_verify::seal(wide.query.as_ref(), &searcher, &spent).unwrap();
    assert_eq!(count::total(&searcher, &wide, &spent).unwrap().value, whole);
    assert!(!crate::regex_verify::stopped(&wide));
    // Without them, it would be partial.
    let alone = index.compile_at(&node, 0, 0, true, &spent, None).unwrap();
    crate::regex_verify::seal(alone.query.as_ref(), &searcher, &spent).unwrap();
    assert!(crate::regex_verify::stopped(&alone));
}

/// SEARCH-05: a prefix stops building with its pass's token on every path
/// a lease's pages take (relevance, a field sort from the top and after a
/// position, explain's scores), and says why: cancelled or out of time,
/// never an internal error. It reads at most one check past the stop.
#[test]
fn a_prefix_stops_on_every_page_path() {
    use crate::prefix::TERMS_PER_CHECK;
    use crate::prefix::tests::{index_of, qz_trip, qz_words};
    let index = Arc::new(index_of(&qz_words(5_000)));
    let after_field = Position::Field {
        present: true,
        key: u64::MAX,
        addr: DocAddress::new(0, 0),
    };
    let cases: [(Sort, Start); 3] = [
        (Sort::Relevance, Start::Offset(0)),
        (Sort::Size { desc: true }, Start::Offset(0)),
        (Sort::Size { desc: true }, Start::After(after_field)),
    ];
    let bound = |from: usize| from + 300 + TERMS_PER_CHECK as usize;
    for (sort, start) in cases {
        for expire in [false, true] {
            let token = if expire {
                CancelToken::new().with_budget(Duration::from_millis(20))
            } else {
                CancelToken::new()
            };
            let (compiled, read) = qz_trip(&index, 300, &token, expire);
            let l = Lease {
                compiled,
                ..slow_lease(&index, sort, Duration::ZERO)
            };
            let r = l.page(start, 50, &token);
            let why = if expire { "out of time" } else { "cancelled" };
            assert!(
                matches!(
                    (&r, expire),
                    (Err(Error::OutOfTime), true) | (Err(Error::Cancelled), false)
                ),
                "{sort:?} {start:?}, {why}: {r:?}"
            );
            let went = read.load(std::sync::atomic::Ordering::Relaxed);
            assert!(
                went <= bound(0),
                "{sort:?} {start:?}, {why}: read {went} of 5,000"
            );
        }
    }
    // Explain scores the page again: stopped there, past the page's own reads.
    let (compiled, read) = qz_trip(&index, usize::MAX, &CancelToken::new(), false);
    let l = Lease {
        compiled,
        ..slow_lease(&index, Sort::Relevance, Duration::ZERO)
    };
    l.page(Start::Offset(0), 50, &CancelToken::new()).unwrap();
    let page = read.load(std::sync::atomic::Ordering::Relaxed);
    let cancel = CancelToken::new();
    let (compiled, read) = qz_trip(&index, page + 300, &cancel, false);
    let l = Lease {
        compiled,
        ..slow_lease(&index, Sort::Relevance, Duration::ZERO)
    };
    let r = crate::explain(&l, 50, &cancel);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    let went = read.load(std::sync::atomic::Ordering::Relaxed);
    assert!(went <= bound(page), "explain read {went}, the page {page}");
}

/// A lease holds no file clause's per-segment document sets once taken,
/// nor after a page, an exact count or an estimate: those are a bitset
/// over each segment that no lease budget counts (X-search-load-10m).
/// Its pages are the same either way.
#[test]
fn a_kept_lease_holds_no_file_clause_sets() {
    let (index, _) = index_with(40, 2);
    // Half the torrents have files.
    append_files(&index, 1..21, 3);
    let index = Arc::new(index);
    // The exclusion keeps it on the file index, so the torrent query
    // joins the clause's ids (`files::IdsQuery`); the file pass itself
    // runs every file (the files here carry only their torrent's id).
    let q = "file:(size:>0 -zzqxnever)";
    let file_lease = || {
        crate::testing::FILE_QUERY
            .with(|f| *f.borrow_mut() = Some(Box::new(tantivy::query::AllQuery)));
        lease(&index, q, Sort::Relevance)
    };
    let l = file_lease();
    assert_eq!(l.total().value, 20);
    assert_eq!(l.compiled().joins.held(), 0, "after the count");
    let first = l.page(Start::Offset(0), 10, &CancelToken::new()).unwrap();
    assert_eq!(first.hits.len(), 10);
    assert!(first.hits.iter().all(|h| (1..21).contains(&h.id)));
    assert_eq!(l.compiled().joins.held(), 0, "after a page");
    assert_eq!(l.exact_total(&CancelToken::new()).unwrap().value, 20);
    l.sampled_estimate(&CancelToken::new()).unwrap();
    assert_eq!(l.compiled().joins.held(), 0, "after the counts");
    // The same pages as another lease's, read by offset.
    let all = scroll(&l, 7, |_| {});
    assert_eq!(all.len(), 20);
    assert_eq!(all, by_offset(&file_lease(), 7));
}

/// A pass a caller holds keeps the sets through the pages inside it, and
/// its guard's end drops them (`Compiled::pass`, X-search-load-10m-b).
#[test]
fn a_held_pass_keeps_the_sets_until_its_guard_goes() {
    let (index, _) = index_with(40, 2);
    append_files(&index, 1..21, 3);
    let index = Arc::new(index);
    crate::testing::FILE_QUERY.with(|f| *f.borrow_mut() = Some(Box::new(tantivy::query::AllQuery)));
    // Taken for its count, so its first page scans, and joins again.
    let node = crate::parse("file:(size:>0 -zzqxnever)").unwrap();
    let (sort, read) = (Sort::Relevance, FirstRead::Count);
    let l = Lease::new_at(index, &node, NOW, 0, sort, read, &CancelToken::new()).unwrap();
    assert_eq!(l.compiled().joins.held(), 0);
    let outer = l.compiled().pass();
    let page = l.page(Start::Offset(0), 10, &CancelToken::new()).unwrap();
    assert_eq!(page.hits.len(), 10);
    assert!(
        l.compiled().joins.held() > 0,
        "the page's own guard ended inside the held pass"
    );
    drop(outer);
    assert_eq!(l.compiled().joins.held(), 0);
}
