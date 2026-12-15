//! Cursors (architecture §8, "Stable pagination"): where the next page of
//! a search starts, inside the snapshot a searcher lease pins.
//!
//! A position is the sort key of the last hit served plus its document
//! address as the tie-break, so "after it" is exact within a snapshot:
//! every document is either before or after, never both.
//!
//! **Two-phase relevance across windows (§8):** results come in windows
//! of [`RERANK_WINDOW`](crate::index::RERANK_WINDOW) phase-1 candidates,
//! each re-ranked with the full features. A window is "the best 200 by
//! phase-1 score after the previous window's last candidate", so a cursor
//! carries that bound and the last re-ranked hit within the window. Order
//! is exact inside a window. A document that would re-rank above the
//! window boundary stays in its own window: the boundary is where the
//! order is approximate, as §8 says, and it's the same on every page, so
//! nothing is served twice or skipped.
//!
//! **Collapsed pages (GS-3):** a cursor of a collapsed search (one row
//! per group, `collapse.rs`) carries the same position (the last row
//! served) and a collapse flag. Nothing else: a later page skips every
//! group with a member ranking at or before the position, so no set of
//! groups seen grows with depth. Such a cursor is written as version 2;
//! an uncollapsed one stays exactly version 1, so cursors written before
//! GS-3 still open.
//!
//! **A key's cursor (X-search-key-cursor):** an API key's view leaves
//! some things out of its hits, and a key's cursor holds only what its
//! view allows. It is a [`KeyCursor`], version 3: the lease, the
//! search's fingerprint and a random [`StepId`], nothing else. Where the
//! next page starts (a [`Mark`]) stays on the server, in the lease's slot
//! (`Leases::remember`, `Leases::recall`), and expires with it.
//!
//! [`Cursor::to_bytes`] and [`KeyCursor::to_bytes`] are the payloads;
//! the API authenticates them (an HMAC) and encodes them for URLs.

use tantivy::DocAddress;

use crate::index::Sort;

/// A searcher lease's id: 128 random bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LeaseId(pub [u8; 16]);

/// Where the next page starts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Position {
    /// Relevance without re-ranking: after this score and address.
    Score { score: f32, addr: DocAddress },
    /// Two-phase relevance: the window of phase-1 candidates after
    /// `start` (`None`: the first window), after its re-ranked hit `last`
    /// (`None`: from the window's top).
    Window {
        start: Option<(f32, DocAddress)>,
        last: Option<(f32, DocAddress)>,
    },
    /// A fast-field sort: after this (has a value, ordered key, address),
    /// the order of `sorted.rs`.
    Field {
        present: bool,
        key: u64,
        addr: DocAddress,
    },
}

/// A cursor's contents.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cursor {
    pub lease: LeaseId,
    /// Identifies the query (and its options) the cursor continues; the
    /// API compares it with the request's.
    pub fingerprint: [u8; 8],
    pub sort: Sort,
    /// Rows served before this cursor's page: its offset (groups, when
    /// collapsed).
    pub served: u64,
    pub position: Position,
    /// The search shows one row per group (GS-3).
    pub collapse: bool,
}

/// An uncollapsed cursor's version, as before GS-3.
const VERSION: u8 = 1;
/// A collapsed cursor's.
const VERSION_COLLAPSED: u8 = 2;
/// A key's cursor's.
const VERSION_KEY: u8 = 3;

/// One step of a key's paging, kept in its lease's slot: 128 random
/// bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StepId(pub [u8; 16]);

/// Where a key's next page starts: what a [`Cursor`] carries beyond its
/// lease and fingerprint, kept on the server.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mark {
    /// Rows served before the page (groups, when collapsed).
    pub served: u64,
    pub position: Position,
    pub collapse: bool,
}

/// A key's cursor: the lease, the search's fingerprint and the step,
/// and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyCursor {
    pub lease: LeaseId,
    pub fingerprint: [u8; 8],
    pub step: StepId,
}

impl KeyCursor {
    /// Its length in bytes: version, lease, fingerprint and step.
    pub const LEN: usize = 1 + 16 + 8 + 16;

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::LEN);
        out.push(VERSION_KEY);
        out.extend_from_slice(&self.lease.0);
        out.extend_from_slice(&self.fingerprint);
        out.extend_from_slice(&self.step.0);
        out
    }

    /// The key cursor in `bytes`, or `None` unless they're exactly one.
    pub fn from_bytes(bytes: &[u8]) -> Option<KeyCursor> {
        let mut r = Reader(bytes);
        if r.u8()? != VERSION_KEY {
            return None;
        }
        let c = KeyCursor {
            lease: LeaseId(r.take()?),
            fingerprint: r.take()?,
            step: StepId(r.take()?),
        };
        r.0.is_empty().then_some(c)
    }

    /// The full cursor this one stands for, with `mark` from its lease.
    pub fn with(&self, mark: Mark, sort: Sort) -> Cursor {
        Cursor {
            lease: self.lease,
            fingerprint: self.fingerprint,
            sort,
            served: mark.served,
            position: mark.position,
            collapse: mark.collapse,
        }
    }
}

fn sort_code(sort: Sort) -> u8 {
    match sort {
        Sort::Relevance => 0,
        Sort::Discovered { desc } => 2 | u8::from(desc),
        Sort::Size { desc } => 4 | u8::from(desc),
        Sort::Files { desc } => 6 | u8::from(desc),
        Sort::Seeders { desc } => 8 | u8::from(desc),
        Sort::Leechers { desc } => 10 | u8::from(desc),
        Sort::Trackers { desc } => 12 | u8::from(desc),
        Sort::Seen { desc } => 14 | u8::from(desc),
    }
}

fn sort_of(code: u8) -> Option<Sort> {
    let desc = code & 1 == 1;
    Some(match code & !1 {
        0 if !desc => Sort::Relevance,
        2 => Sort::Discovered { desc },
        4 => Sort::Size { desc },
        6 => Sort::Files { desc },
        8 => Sort::Seeders { desc },
        10 => Sort::Leechers { desc },
        12 => Sort::Trackers { desc },
        14 => Sort::Seen { desc },
        _ => return None,
    })
}

fn put_addr(out: &mut Vec<u8>, a: DocAddress) {
    out.extend_from_slice(&a.segment_ord.to_le_bytes());
    out.extend_from_slice(&a.doc_id.to_le_bytes());
}

fn put_scored(out: &mut Vec<u8>, s: Option<(f32, DocAddress)>) {
    match s {
        None => out.push(0),
        Some((score, addr)) => {
            out.push(1);
            out.extend_from_slice(&score.to_bits().to_le_bytes());
            put_addr(out, addr);
        }
    }
}

/// Reads fixed-size fields off the front of a slice.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|b| b[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }

    /// Scores are finite: a NaN or infinity was never served.
    fn score(&mut self) -> Option<f32> {
        Some(f32::from_bits(self.u32()?)).filter(|s| s.is_finite())
    }

    fn addr(&mut self) -> Option<DocAddress> {
        Some(DocAddress::new(self.u32()?, self.u32()?))
    }

    fn scored(&mut self) -> Option<Option<(f32, DocAddress)>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some((self.score()?, self.addr()?))),
            _ => None,
        }
    }
}

impl Cursor {
    /// What a key's cursor keeps on the server instead.
    pub fn mark(&self) -> Mark {
        Mark {
            served: self.served,
            position: self.position,
            collapse: self.collapse,
        }
    }

    /// At most 61 bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(61);
        out.push(if self.collapse {
            VERSION_COLLAPSED
        } else {
            VERSION
        });
        out.extend_from_slice(&self.lease.0);
        out.extend_from_slice(&self.fingerprint);
        out.push(sort_code(self.sort));
        out.extend_from_slice(&self.served.to_le_bytes());
        match self.position {
            Position::Score { score, addr } => {
                out.push(0);
                out.extend_from_slice(&score.to_bits().to_le_bytes());
                put_addr(&mut out, addr);
            }
            Position::Window { start, last } => {
                out.push(1);
                put_scored(&mut out, start);
                put_scored(&mut out, last);
            }
            Position::Field { present, key, addr } => {
                out.push(2);
                out.push(u8::from(present));
                out.extend_from_slice(&key.to_le_bytes());
                put_addr(&mut out, addr);
            }
        }
        out
    }

    /// The cursor in `bytes`, or `None` unless they're exactly one this
    /// build writes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Cursor> {
        let mut r = Reader(bytes);
        let collapse = match r.u8()? {
            VERSION => false,
            VERSION_COLLAPSED => true,
            _ => return None,
        };
        let lease = LeaseId(r.take()?);
        let fingerprint = r.take()?;
        let sort = sort_of(r.u8()?)?;
        let served = r.u64()?;
        let position = match r.u8()? {
            0 => Position::Score {
                score: r.score()?,
                addr: r.addr()?,
            },
            1 => Position::Window {
                start: r.scored()?,
                last: r.scored()?,
            },
            2 => Position::Field {
                present: match r.u8()? {
                    0 => false,
                    1 => true,
                    _ => return None,
                },
                key: r.u64()?,
                addr: r.addr()?,
            },
            _ => return None,
        };
        // The position must fit the sort.
        let fits = matches!(
            (sort, position),
            (
                Sort::Relevance,
                Position::Score { .. } | Position::Window { .. }
            ) | (
                Sort::Discovered { .. }
                    | Sort::Size { .. }
                    | Sort::Files { .. }
                    | Sort::Seeders { .. }
                    | Sort::Leechers { .. }
                    | Sort::Trackers { .. }
                    | Sort::Seen { .. },
                Position::Field { .. }
            )
        );
        (fits && r.0.is_empty()).then_some(Cursor {
            lease,
            fingerprint,
            sort,
            served,
            position,
            collapse,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn addr() -> impl Strategy<Value = DocAddress> {
        (any::<u32>(), any::<u32>()).prop_map(|(s, d)| DocAddress::new(s, d))
    }

    fn scored() -> impl Strategy<Value = Option<(f32, DocAddress)>> {
        proptest::option::of((-1e30f32..1e30, addr()))
    }

    fn sorted() -> impl Strategy<Value = Sort> {
        prop_oneof![
            any::<bool>().prop_map(|desc| Sort::Discovered { desc }),
            any::<bool>().prop_map(|desc| Sort::Size { desc }),
            any::<bool>().prop_map(|desc| Sort::Files { desc }),
            any::<bool>().prop_map(|desc| Sort::Seeders { desc }),
            any::<bool>().prop_map(|desc| Sort::Leechers { desc }),
            any::<bool>().prop_map(|desc| Sort::Trackers { desc }),
            any::<bool>().prop_map(|desc| Sort::Seen { desc }),
        ]
    }

    fn cursor() -> impl Strategy<Value = Cursor> {
        let head = (any::<[u8; 16]>(), any::<[u8; 8]>(), any::<u64>());
        let relevance = (
            head,
            prop_oneof![
                (-1e30f32..1e30, addr()).prop_map(|(score, addr)| Position::Score { score, addr }),
                (scored(), scored()).prop_map(|(start, last)| Position::Window { start, last }),
            ],
        )
            .prop_map(|(h, p)| (h, Sort::Relevance, p));
        let field = (
            head,
            sorted(),
            (any::<bool>(), any::<u64>(), addr())
                .prop_map(|(present, key, addr)| Position::Field { present, key, addr }),
        );
        (prop_oneof![relevance, field], any::<bool>()).prop_map(
            |(((lease, fingerprint, served), sort, position), collapse)| Cursor {
                lease: LeaseId(lease),
                fingerprint,
                sort,
                served,
                position,
                collapse,
            },
        )
    }

    proptest! {
        #[test]
        fn cursors_round_trip_in_at_most_61_bytes(c in cursor()) {
            let b = c.to_bytes();
            prop_assert!(b.len() <= 61, "{} bytes", b.len());
            prop_assert_eq!(Cursor::from_bytes(&b), Some(c));
        }

        #[test]
        fn any_bytes_parse_or_are_refused_without_panicking(b in proptest::collection::vec(any::<u8>(), 0..80)) {
            if let Some(c) = Cursor::from_bytes(&b) {
                prop_assert_eq!(c.to_bytes(), b, "only canonical bytes parse");
            }
        }

        #[test]
        fn key_cursors_round_trip_and_hold_nothing_else(
            lease in any::<[u8; 16]>(), fingerprint in any::<[u8; 8]>(), step in any::<[u8; 16]>(),
        ) {
            let k = KeyCursor { lease: LeaseId(lease), fingerprint, step: StepId(step) };
            let b = k.to_bytes();
            let mut want = vec![3u8];
            want.extend_from_slice(&lease);
            want.extend_from_slice(&fingerprint);
            want.extend_from_slice(&step);
            prop_assert_eq!(&b, &want);
            prop_assert_eq!(b.len(), KeyCursor::LEN);
            prop_assert_eq!(KeyCursor::from_bytes(&b), Some(k));
            // Neither form reads as the other.
            prop_assert_eq!(Cursor::from_bytes(&b), None);
            for cut in 1..b.len() {
                prop_assert_eq!(KeyCursor::from_bytes(&b[..cut]), None);
            }
            let mut longer = b.clone();
            longer.push(0);
            prop_assert_eq!(KeyCursor::from_bytes(&longer), None);
        }

        #[test]
        fn a_full_cursor_never_reads_as_a_key_cursor(c in cursor()) {
            prop_assert_eq!(KeyCursor::from_bytes(&c.to_bytes()), None);
            let k = KeyCursor { lease: c.lease, fingerprint: c.fingerprint, step: StepId([5; 16]) };
            prop_assert_eq!(k.with(c.mark(), c.sort), c);
        }

        #[test]
        fn any_bytes_parse_as_a_key_cursor_only_if_canonical(b in proptest::collection::vec(any::<u8>(), 0..60)) {
            if let Some(k) = KeyCursor::from_bytes(&b) {
                prop_assert_eq!(k.to_bytes(), b);
            }
        }

        #[test]
        fn truncated_or_extended_cursors_are_refused(c in cursor(), cut in 1usize..61, extra in any::<u8>()) {
            let b = c.to_bytes();
            let cut = cut.min(b.len());
            prop_assert_eq!(Cursor::from_bytes(&b[..b.len() - cut]), None);
            let mut longer = b.clone();
            longer.push(extra);
            prop_assert_eq!(Cursor::from_bytes(&longer), None);
        }
    }

    #[test]
    fn a_position_must_fit_its_sort_and_scores_be_finite() {
        let c = Cursor {
            lease: LeaseId([1; 16]),
            fingerprint: [2; 8],
            sort: Sort::Relevance,
            served: 50,
            position: Position::Score {
                score: 1.5,
                addr: DocAddress::new(0, 3),
            },
            collapse: false,
        };
        let mut b = c.to_bytes();
        // Sort byte (after version, lease and fingerprint) → size desc.
        b[25] = 5;
        assert_eq!(Cursor::from_bytes(&b), None);
        let nan = Cursor {
            position: Position::Score {
                score: f32::NAN,
                addr: DocAddress::new(0, 3),
            },
            ..c
        };
        assert_eq!(Cursor::from_bytes(&nan.to_bytes()), None);
        // Relevance with the descending bit set isn't a sort.
        let mut b = c.to_bytes();
        b[25] = 1;
        assert_eq!(Cursor::from_bytes(&b), None);
    }

    /// A cursor written before GS-3 (version 1, these exact bytes) still
    /// opens, uncollapsed; collapse only changes the version byte, and an
    /// unknown version is refused.
    #[test]
    fn version_one_cursors_still_open_and_collapse_is_version_two() {
        let mut v1 = vec![1u8];
        v1.extend_from_slice(&[7; 16]);
        v1.extend_from_slice(&[9; 8]);
        v1.push(9); // seeders, descending
        v1.extend_from_slice(&50u64.to_le_bytes());
        v1.push(2);
        v1.push(1);
        v1.extend_from_slice(&123u64.to_le_bytes());
        v1.extend_from_slice(&4u32.to_le_bytes());
        v1.extend_from_slice(&5u32.to_le_bytes());
        let c = Cursor::from_bytes(&v1).expect("a v1 cursor");
        assert!(!c.collapse);
        assert_eq!(c.sort, Sort::Seeders { desc: true });
        assert_eq!(
            c.to_bytes(),
            v1,
            "uncollapsed cursors are written as before"
        );
        let collapsed = Cursor {
            collapse: true,
            ..c
        };
        let b = collapsed.to_bytes();
        assert_eq!(b[0], 2);
        assert_eq!(&b[1..], &v1[1..]);
        assert_eq!(Cursor::from_bytes(&b), Some(collapsed));
        let mut v3 = v1.clone();
        v3[0] = 3;
        assert_eq!(Cursor::from_bytes(&v3), None);
    }
}
