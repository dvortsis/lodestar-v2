//! The funnel's counts and the saved fetch queue, kept to one moment
//! (X-funnel-crash-reconcile, §19.8).
//!
//! A crash loses what's in memory. The funnel still adds up after it only
//! if what's on disk is one moment's: each key counted as harvested there
//! has its end counted there too, or has a row in the saved queue. So
//! whatever counts a find, an end or a late result's correction also notes
//! the row it adds or ends here, under one lock with the count, and the
//! writer takes both together ([`Books::drain`]) and writes them in one
//! transaction ([`lodestar_store::QueueDelta`]).
//!
//! They're taken every few seconds, not with every batch: a crash loses
//! both. A torrent stored meanwhile may then be on disk with neither its
//! find nor its end counted. The recount that follows a crash adds both
//! ([`lodestar_store::Store::repair_rollups`]).
//!
//! A stored torrent's end is counted just after its commit, so a crash in
//! between leaves its row. The next start counts it
//! (`start_queue` in `lib.rs`).
//!
//! **Bound.** A find and its end between two flushes cancel out and leave
//! no note. What's left is at most one note per lease open now, and one per
//! saved row whose lease has ended since the last flush, however long the
//! store can't be written.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use lodestar_cluster::{Lease, RestoredLease, Token};
use lodestar_metainfo::InfoHash;
use lodestar_sources::FunnelCounts;
use lodestar_store::{CohortCount, Counter, QueuedKey, SourceId};

use crate::rollups::{Rollups, metric};

#[derive(Debug, Default)]
pub(crate) struct Books {
    /// Sources whose every find is private, as a bitset.
    private_sources: AtomicU64,
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    notes: HashMap<InfoHash, Note>,
    /// Keys being claimed now whose find is private (§18.7).
    private: HashSet<InfoHash>,
}

/// What the next flush does to a key's saved row.
#[derive(Debug, Default)]
struct Note {
    /// Found under this token since the last flush, and not ended.
    add: Option<(Token, QueuedKey)>,
    /// The saved row's lease ended.
    ended: Option<End>,
}

/// The leases of a key that ended since the last flush.
#[derive(Debug, Clone, Copy)]
struct End {
    first: Token,
    last: Token,
    /// The first's, which is the saved row's. A later find's may be purged
    /// before the flush, and the store skips a purged source's ends.
    source: SourceId,
}

impl Inner {
    fn added(&mut self, token: Token, row: QueuedKey) {
        let note = self.notes.entry(row.info_hash).or_default();
        // The events of two leases of a key may come out of order: one that
        // had ended already, or that isn't the newest, adds nothing. Only
        // since the last flush: a find told after a flush that took its end
        // adds a row no lease is behind. The next start fetches that key
        // once more, or finds it stored.
        if note.ended.is_none_or(|e| token > e.last) && note.add.is_none_or(|(a, _)| token > a) {
            note.add = Some((token, row));
        }
    }

    /// The lease `token` ended the find it was granted for, or a later one:
    /// a re-grant's token is higher than the first grant's. Told only after
    /// a flush that took a newer find of the key, it ends that one's row:
    /// a crash before the newer lease ends then loses the key, counted.
    fn ended(&mut self, key: &InfoHash, token: Token, source: SourceId) {
        let note = self.notes.entry(*key).or_default();
        if note.add.is_some_and(|(added, _)| added <= token) {
            note.add = None;
            if note.ended.is_none() {
                self.notes.remove(key);
            }
            return;
        }
        let end = note.ended.get_or_insert(End {
            first: token,
            last: token,
            source,
        });
        end.last = end.last.max(token);
        if token < end.first {
            (end.first, end.source) = (token, source);
        }
    }
}

/// What a flush takes: the counts, and the saved queue's rows they go with.
#[derive(Debug, Default)]
pub(crate) struct Taken {
    pub cohorts: Vec<CohortCount>,
    pub counters: Vec<Counter>,
    pub rows: Rows,
}

/// Changes to the saved queue's rows, in key order.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Rows {
    pub added: Vec<QueuedKey>,
    pub ended: Vec<(InfoHash, SourceId)>,
}

impl Rows {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.ended.is_empty()
    }

    /// These changes, then `later`'s.
    fn then(self, later: Rows) -> Rows {
        let mut by: HashMap<InfoHash, (Option<SourceId>, Option<QueuedKey>)> = HashMap::new();
        for r in [self, later] {
            for (key, source) in r.ended {
                // The first end is the saved row's ([`End::source`]).
                let (ended, added) = by.entry(key).or_default();
                ended.get_or_insert(source);
                *added = None;
            }
            for row in r.added {
                by.entry(row.info_hash).or_default().1 = Some(row);
            }
        }
        let mut out = Rows::default();
        for (key, (ended, added)) in by {
            out.ended.extend(ended.map(|source| (key, source)));
            out.added.extend(added);
        }
        out.sorted()
    }

    fn sorted(mut self) -> Rows {
        self.added.sort_unstable_by_key(|r| r.info_hash.0);
        self.ended.sort_unstable_by_key(|(k, _)| k.0);
        self
    }
}

/// The counts and rows of a batch that no try will write: they go with the
/// next flush. Without them, a later end would count a find that never was.
#[derive(Debug, Default)]
pub(crate) struct Owed {
    cohorts: Vec<CohortCount>,
    late: Vec<Counter>,
    rows: Rows,
}

impl Owed {
    /// Keeps what the funnel needs of a lost batch: its other counters are
    /// lost with it, as before.
    pub fn keep(&mut self, cohorts: Vec<CohortCount>, counters: &[Counter], rows: Rows) {
        self.cohorts = summed(std::mem::take(&mut self.cohorts), cohorts, |c| {
            ((c.cohort, c.source, c.stage, c.reason), &mut c.count)
        });
        let late = (counters.iter())
            .filter(|c| c.metric == metric::LATE_RESULTS)
            .copied()
            .collect();
        self.late = summed(std::mem::take(&mut self.late), late, |c| {
            ((c.hour, c.dim, c.key), &mut c.value)
        });
        self.rows = std::mem::take(&mut self.rows).then(rows);
    }

    pub fn is_empty(&self) -> bool {
        self.cohorts.is_empty() && self.late.is_empty() && self.rows.is_empty()
    }

    /// What's owed, then `now`.
    pub fn with(&mut self, now: Taken) -> Taken {
        let owed = std::mem::take(self);
        if owed.is_empty() {
            return now;
        }
        let mut counters = owed.late;
        counters.extend(now.counters);
        let cohorts = summed(owed.cohorts, now.cohorts, |c| {
            ((c.cohort, c.source, c.stage, c.reason), &mut c.count)
        });
        Taken {
            cohorts,
            counters,
            rows: owed.rows.then(now.rows),
        }
    }
}

fn summed<T, K: Ord>(
    mut into: Vec<T>,
    from: Vec<T>,
    parts: impl Fn(&mut T) -> (K, &mut i64),
) -> Vec<T> {
    let mut at: std::collections::BTreeMap<K, usize> = (into.iter_mut().enumerate())
        .map(|(i, t)| (parts(t).0, i))
        .collect();
    for mut t in from {
        let (key, n) = parts(&mut t);
        let n = *n;
        match at.get(&key) {
            Some(&i) => *parts(&mut into[i]).1 += n,
            None => {
                at.insert(key, into.len());
                into.push(t);
            }
        }
    }
    into
}

impl Books {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Set before any key is claimed.
    pub fn set_private_sources(&self, bits: u64) {
        self.private_sources.store(bits, Ordering::Release);
    }

    fn row(&self, key: &InfoHash, l: &RestoredLease, private: bool) -> QueuedKey {
        let mask = self.private_sources.load(Ordering::Acquire);
        let sources = l.sources | (1u64 << l.source.get());
        QueuedKey {
            info_hash: *key,
            source: l.source,
            cohort: l.cohort,
            strategy: l.strategy,
            priority: 0,
            attempts: 0,
            private_source: private || (mask != 0 && sources & !mask == 0),
            // The next save names it (`Store::refresh_fetch_queue`): until
            // then, a crash gives the key to the built-in worker.
            held: None,
        }
    }

    /// Runs `claim` for a private find of `key` (§18.7), so the row it may
    /// add says so from the start.
    pub fn claiming_private<T>(&self, key: InfoHash, claim: impl FnOnce() -> T) -> T {
        self.lock().private.insert(key);
        let claimed = claim();
        self.lock().private.remove(&key);
        claimed
    }

    /// `key` was found and leased for the first time: `count` counts it.
    pub fn found(&self, key: &InfoHash, l: &Lease, count: impl FnOnce()) {
        let mut inner = self.lock();
        count();
        if crate::in_funnel(l.cohort) {
            let private = inner.private.contains(key);
            let row = self.row(key, &(*l).into(), private);
            inner.added(l.token, row);
        }
    }

    /// The lease `l` of `key` ended: `count` counts how.
    pub fn ended(&self, key: &InfoHash, l: &Lease, count: impl FnOnce()) {
        let mut inner = self.lock();
        count();
        if crate::in_funnel(l.cohort) {
            inner.ended(key, l.token, l.source);
        }
    }

    /// A late result's key, leased again for its commit by `lease`, if it
    /// may be: `count` counts the correction.
    pub fn late(
        &self,
        key: &InfoHash,
        l: &RestoredLease,
        lease: impl FnOnce() -> Option<Token>,
        count: impl FnOnce(),
    ) -> Option<Token> {
        let mut inner = self.lock();
        let token = lease()?;
        if crate::in_funnel(l.cohort) {
            count();
            let row = self.row(key, l, false);
            inner.added(token, row);
        }
        Some(token)
    }

    /// Everything counted and noted since the last call, at one moment.
    pub fn drain(&self, funnel: &FunnelCounts, rollups: &Rollups) -> Taken {
        let (notes, cohorts, counters) = {
            let mut inner = self.lock();
            let notes = std::mem::take(&mut inner.notes);
            (notes, funnel.drain(), rollups.drain())
        };
        let mut rows = Rows::default();
        for (key, note) in notes {
            rows.ended.extend(note.ended.map(|e| (key, e.source)));
            rows.added.extend(note.add.map(|(_, row)| row));
        }
        Taken {
            cohorts,
            counters,
            rows: rows.sorted(),
        }
    }

    #[cfg(test)]
    pub fn notes(&self) -> usize {
        self.lock().notes.len()
    }
}

#[cfg(test)]
mod tests {
    use lodestar_cluster::WorkerId;
    use lodestar_sources::{Funnel, Stage};

    use super::*;

    fn src(n: u8) -> SourceId {
        SourceId::new(n).unwrap()
    }

    fn key(n: u8) -> InfoHash {
        InfoHash([n; 20])
    }

    fn lease(token: u64, cohort: i64) -> Lease {
        Lease {
            holder: WorkerId(7),
            token: Token(token),
            cohort,
            source: src(1),
            sources: 1 << 1,
            strategy: 3,
            discovered_at: 0,
            finder: None,
        }
    }

    #[derive(Default)]
    struct Rig {
        books: Books,
        funnel: FunnelCounts,
        rollups: Rollups,
    }

    impl Rig {
        fn found(&self, k: u8, token: u64, cohort: i64) {
            self.books.found(&key(k), &lease(token, cohort), || {
                self.funnel.record(cohort, src(1), Stage::Harvested, None);
            });
        }

        fn ended(&self, k: u8, token: u64) {
            self.books.ended(&key(k), &lease(token, 5), || {
                self.funnel.record(5, src(1), Stage::Stored, None);
            });
        }

        fn drain(&self) -> Taken {
            self.books.drain(&self.funnel, &self.rollups)
        }
    }

    fn keys(rows: &Rows) -> (Vec<u8>, Vec<u8>) {
        (
            rows.added.iter().map(|r| r.info_hash.0[0]).collect(),
            rows.ended.iter().map(|(k, _)| k.0[0]).collect(),
        )
    }

    /// Each row goes with its count, and a key found and ended between two
    /// flushes leaves no note.
    #[test]
    fn a_row_comes_and_goes_with_its_count() {
        let r = Rig::default();
        r.found(2, 10, 5);
        r.found(1, 11, 5);
        r.found(3, 12, 5);
        r.ended(3, 12);
        assert_eq!(r.books.notes(), 2, "a find and its end cancel out");
        let t = r.drain();
        assert_eq!(keys(&t.rows), (vec![1, 2], vec![]));
        assert_eq!((t.rows.added[0].cohort, t.rows.added[0].strategy), (5, 3));
        let counts: Vec<_> = t.cohorts.iter().map(|c| (c.stage, c.count)).collect();
        assert_eq!(counts, [(1, 3), (4, 1)]);
        assert!(r.drain().rows.is_empty() && r.books.notes() == 0);
        // Ended by a re-grant's lease, whose token is higher.
        r.ended(1, 40);
        assert_eq!(keys(&r.drain().rows), (vec![], vec![1]));
        // Found anew after its end: the old row goes, the new one comes.
        r.ended(2, 10);
        r.found(2, 50, 6);
        let t = r.drain();
        assert_eq!(keys(&t.rows), (vec![2], vec![2]));
        assert_eq!(t.rows.added[0].cohort, 6);
    }

    /// A key's events are told apart by their leases' tokens, in whatever
    /// order they come.
    #[test]
    fn events_out_of_order_leave_no_row_behind() {
        let r = Rig::default();
        // The end of the find under 10, told before the find itself.
        r.ended(1, 10);
        r.found(1, 10, 5);
        assert_eq!(keys(&r.drain().rows), (vec![], vec![1]));
        // A new find told before the end of the saved one's lease.
        r.found(2, 30, 6);
        r.ended(2, 20);
        assert_eq!(keys(&r.drain().rows), (vec![2], vec![2]));
        // An older find told after a newer one, whose row stays.
        r.found(3, 50, 8);
        r.found(3, 40, 7);
        assert_eq!(r.drain().rows.added[0].cohort, 8);
        // A find told after two ends, the later of a newer lease: it has
        // ended too.
        r.ended(4, 10);
        r.ended(4, 30);
        r.found(4, 20, 5);
        assert_eq!(keys(&r.drain().rows), (vec![], vec![4]));
    }

    /// The end of a saved row names that row's source, whatever became of
    /// the key since, in one flush or over lost ones: a later find's source
    /// may be purged, and the store skips a purged source's ends.
    #[test]
    fn a_saved_rows_end_names_its_own_source() {
        let of = |token, source| Lease {
            source: src(source),
            ..lease(token, 5)
        };
        let saved = [(key(1), src(1))];
        // The row's lease under 1 ends, then another source's find under 2,
        // told in either order.
        for order in [[1, 2], [2, 1]] {
            let r = Rig::default();
            for token in order {
                (r.books).ended(&key(1), &of(token, token as u8), || {});
            }
            assert_eq!(r.drain().rows.ended, saved, "{order:?}");
        }
        let r = Rig::default();
        let mut owed = Owed::default();
        r.books.ended(&key(1), &of(1, 1), || {});
        r.books.found(&key(1), &of(2, 2), || {});
        let first = r.drain();
        assert_eq!(
            (&first.rows.ended[..], first.rows.added.len()),
            (&saved[..], 1)
        );
        owed.keep(first.cohorts, &first.counters, first.rows);
        r.books.ended(&key(1), &of(2, 2), || {});
        let t = owed.with(r.drain());
        assert_eq!((&t.rows.ended[..], t.rows.added.len()), (&saved[..], 0));
    }

    /// However long nothing is flushed, what's noted is at most a note per
    /// open lease and one per saved row whose lease has ended.
    #[test]
    fn the_notes_are_bounded_by_the_leases() {
        let r = Rig::default();
        (0..10).for_each(|k| r.found(k, 1 + u64::from(k), 5));
        r.drain();
        let mut token = 100;
        for _ in 0..1_000 {
            for k in 0..20 {
                token += 1;
                r.found(k, token, 5);
                r.ended(k, token);
            }
        }
        assert!(r.books.notes() <= 10, "{} notes", r.books.notes());
        (0..10).for_each(|k| r.ended(k, 1 + u64::from(k)));
        assert_eq!(r.books.notes(), 10, "the saved rows' ends");
        (20..25).for_each(|k| r.found(k, 1_000_000, 5));
        assert_eq!(r.books.notes(), 15);
    }

    /// A refetch isn't the funnel's, so it's never saved.
    #[test]
    fn a_refetch_has_no_row() {
        let r = Rig::default();
        let l = lease(1, crate::REFETCH_COHORT);
        r.books.found(&key(1), &l, || {});
        r.books.ended(&key(2), &l, || {});
        let late = r.books.late(
            &key(3),
            &l.into(),
            || Some(Token(9)),
            || panic!("not counted"),
        );
        assert_eq!(late, Some(Token(9)));
        assert!(r.drain().rows.is_empty());
    }

    /// A private find's row says so from the first flush (§18.7): the
    /// find's own mark, or every source being a private one.
    #[test]
    fn a_private_finds_row_says_so() {
        let r = Rig::default();
        (r.books).claiming_private(key(1), || r.found(1, 1, 5));
        r.found(2, 2, 5);
        assert_eq!(
            (r.drain().rows.added.iter())
                .map(|q| q.private_source)
                .collect::<Vec<_>>(),
            [true, false]
        );
        // Not the next find of the same key.
        r.ended(1, 1);
        r.found(1, 3, 5);
        assert!(!r.drain().rows.added[0].private_source);
        r.books.set_private_sources(1 << 1);
        r.found(4, 4, 5);
        assert!(r.drain().rows.added[0].private_source);
        r.books.set_private_sources(1 << 2);
        r.found(5, 5, 5);
        assert!(!r.drain().rows.added[0].private_source);
    }

    /// A lost batch's counts and rows go with the next one, in order.
    #[test]
    fn a_lost_batch_is_owed() {
        let r = Rig::default();
        let mut owed = Owed::default();
        r.found(1, 1, 5);
        r.found(2, 2, 5);
        r.rollups.add(0, metric::LATE_RESULTS, src(1), 0, 2);
        r.rollups.add(0, metric::STORED, src(1), 0, 9);
        let first = r.drain();
        owed.keep(first.cohorts, &first.counters, first.rows);
        r.ended(1, 1);
        r.found(3, 3, 5);
        let second = r.drain();
        owed.keep(second.cohorts, &second.counters, second.rows);
        r.ended(2, 2);
        let t = owed.with(r.drain());
        assert_eq!(keys(&t.rows), (vec![3], vec![1, 2]));
        let counts: Vec<_> = t.cohorts.iter().map(|c| (c.stage, c.count)).collect();
        assert_eq!(counts, [(1, 3), (4, 2)]);
        let late: Vec<_> = (t.counters.iter()).map(|c| (c.metric, c.value)).collect();
        assert_eq!(late, [(metric::LATE_RESULTS, 2)]);
        let none = owed.with(Taken::default());
        assert!(none.cohorts.is_empty() && none.rows.is_empty());
    }
}
