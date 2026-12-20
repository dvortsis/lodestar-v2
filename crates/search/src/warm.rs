//! The cold-start warm-up (X-cold-search-503): the fast-field columns a
//! search may read whole, read once in the background after the serving
//! index opens, so the first such search after a start with an empty
//! page cache doesn't fault them in at random.
//!
//! **Why these columns.** A `file:(…)` clause with a size bound that
//! isn't one of the torrent index's code floors ([`crate::files::size_code`])
//! has an edge the file index answers: every file of the extension (or
//! of the edge's size bucket) has its size checked in the file index's
//! `size` column, and each match's torrent read from its `torrent`
//! column. A typed bound in decimal units (`size:>50MB`, 50,000,000
//! bytes) is never on a floor, so the first such search reads most of
//! the `size` column, spread over every file segment. With the page
//! cache empty that's one disk read per few pages touched; at 800,000
//! synthetic torrents it was 21.2 MB of the file index's 25.6 MB of fast
//! fields, two thirds of everything the search read (the decisions
//! file has the measurement). A clause the file index selects by
//! itself also scans the torrent index's `id` column ([`crate::files`],
//! `IdsQuery`), which is small (ids grow with the documents).
//!
//! **What it does.** One thread reads those columns front to back, in
//! [`WARM`]'s order, a [`CHUNK`] at a time, touching every page of each
//! column's bytes in the index's memory map, so the kernel reads them
//! ahead in large sequential reads and keeps them in the page cache.
//! Nothing is copied: the pages are the ones searches read.
//!
//! **Bounds.** At most [`WARM_AT_MOST`] bytes per index. It checks its
//! stop before each chunk (the serving index's stop, or the index no
//! longer serving after a swap) and ends within a chunk's read. It
//! changes nothing on disk and holds no lock a search or the indexer
//! takes: a search that needs a page the warm-up hasn't reached yet
//! reads it itself, as it always did.

use std::hint::black_box;

use tantivy::Searcher;
use tantivy::columnar::DynamicColumnHandle;

use crate::index::SearchIndex;

/// The most bytes one warm-up reads (the runner's call, X-cold-search-503):
/// the file index's `size` column at about the corpus the 10M import
/// ran, with room. It's page cache, not the process's own memory: the
/// kernel drops it first under pressure.
pub const WARM_AT_MOST: u64 = 1 << 30;

/// Bytes read between two checks of the stop.
pub(crate) const CHUNK: usize = 1 << 20;

/// Every page of a chunk is touched; 4 KiB is the smallest page any
/// supported platform maps.
const PAGE: usize = 4096;

/// Which index a warmed column is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Torrents,
    Files,
}

/// The columns warmed, in order: the file index's `size` first (read
/// whole by an off-floor size bound), then its `torrent` (read for
/// every matching file), then the torrent index's `id` (a file clause's
/// join).
pub const WARM: [(Side, &str); 3] = [
    (Side::Files, "size"),
    (Side::Files, "torrent"),
    (Side::Torrents, "id"),
];

/// What a warm-up read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Warmed {
    /// Bytes of column data read.
    pub bytes: u64,
    /// Per-segment columns read whole.
    pub columns: u32,
    /// It stopped at [`WARM_AT_MOST`] (or the budget given) before the
    /// last column.
    pub capped: bool,
    /// It was stopped before the end.
    pub stopped: bool,
}

impl SearchIndex {
    /// Reads [`WARM`]'s columns of the current snapshot into the page
    /// cache, at most `budget` bytes, checking `stop` before each chunk.
    /// The serving index runs it on a thread of its own after a start
    /// ([`crate::Serving`]); a tool can run it before a first search.
    /// A column the index doesn't have (an older schema) is skipped, and
    /// a column that can't be opened ends the warm-up: it's only a head
    /// start, and the search that needs it reports the error.
    pub fn warm(&self, budget: u64, stop: &dyn Fn() -> bool) -> Warmed {
        let snapshots = [self.searcher(), self.files_searcher()];
        let mut warmed = Warmed::default();
        let mut left = budget;
        for (side, name) in WARM {
            let searcher = match side {
                Side::Torrents => &snapshots[0],
                Side::Files => &snapshots[1],
            };
            let Ok(handles) = column_handles(searcher, name) else {
                return warmed;
            };
            for handle in handles {
                if stop() {
                    warmed.stopped = true;
                    return warmed;
                }
                if left == 0 {
                    warmed.capped = true;
                    return warmed;
                }
                let Ok(bytes) = handle.file_slice().read_bytes() else {
                    return warmed;
                };
                let take = bytes.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                let (read, stopped) = touch(&bytes[..take], stop);
                warmed.bytes += read as u64;
                left -= read as u64;
                if stopped {
                    warmed.stopped = true;
                    return warmed;
                }
                if take == bytes.len() {
                    warmed.columns += 1;
                } else {
                    warmed.capped = true;
                    return warmed;
                }
            }
        }
        warmed
    }
}

/// Every segment's handles to the column `name`, largest segment first:
/// under the cap, the most documents warmed for the bytes. None for a
/// segment (or an index) without it.
fn column_handles(searcher: &Searcher, name: &str) -> tantivy::Result<Vec<DynamicColumnHandle>> {
    let mut segs: Vec<_> = searcher.segment_readers().iter().collect();
    segs.sort_by_key(|s| std::cmp::Reverse(s.max_doc()));
    let mut out = Vec::new();
    for seg in segs {
        out.extend(seg.fast_fields().dynamic_column_handles(name)?);
    }
    Ok(out)
}

/// Touches every page of `bytes`, a [`CHUNK`] at a time, checking `stop`
/// before each. Returns the bytes covered and whether it was stopped.
fn touch(bytes: &[u8], stop: &dyn Fn() -> bool) -> (usize, bool) {
    let mut read = 0;
    for chunk in bytes.chunks(CHUNK) {
        if stop() {
            return (read, true);
        }
        let mut acc = 0u8;
        for at in (0..chunk.len()).step_by(PAGE) {
            acc ^= chunk[at];
        }
        // The last byte too, so a chunk's partial last page is read.
        if let Some(&last) = chunk.last() {
            acc ^= last;
        }
        black_box(acc);
        read += chunk.len();
    }
    (read, false)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tantivy::indexer::NoMergePolicy;
    use tantivy::{HasLen, TantivyDocument};

    use super::*;
    use crate::testing::index_with;

    /// An in-memory index of `n` torrents in two segments, each with
    /// `per` files of varied sizes in a file-index segment of its own
    /// per two torrents' worth of ids (`per` 0: no files at all).
    fn with_files(n: u64, per: u64) -> SearchIndex {
        let (index, _) = index_with(n, 2);
        if per == 0 {
            return index;
        }
        let f = *index.file_fields();
        let (raw, reader) = index.raw_files();
        for half in [1..n / 2 + 1, n / 2 + 1..n + 1] {
            let mut w: tantivy::IndexWriter = raw.writer_with_num_threads(1, 15 << 20).unwrap();
            w.set_merge_policy(Box::new(NoMergePolicy));
            for id in half {
                for i in 0..per {
                    let mut d = TantivyDocument::new();
                    d.add_u64(f.torrent, id);
                    d.add_u64(f.index, i);
                    d.add_u64(f.size, (id * 7_919 + i * 104_729) % 90_000_000);
                    w.add_document(d).unwrap();
                }
            }
            w.commit().unwrap();
        }
        reader.reload().unwrap();
        index
    }

    /// The bytes of `name`'s column over every segment of `searcher`.
    fn column_bytes(searcher: &Searcher, name: &str) -> u64 {
        column_handles(searcher, name)
            .unwrap()
            .iter()
            .map(|h| h.file_slice().len() as u64)
            .sum()
    }

    fn planned(index: &SearchIndex) -> (u64, u32) {
        let (t, f) = (index.searcher(), index.files_searcher());
        let mut bytes = 0;
        let mut columns = 0;
        for (side, name) in WARM {
            let s = match side {
                Side::Torrents => &t,
                Side::Files => &f,
            };
            bytes += column_bytes(s, name);
            columns += column_handles(s, name).unwrap().len() as u32;
        }
        (bytes, columns)
    }

    #[test]
    fn reads_every_planned_column_whole() {
        let index = with_files(400, 5);
        let (bytes, columns) = planned(&index);
        assert!(bytes > 0, "the sample has files, so the columns have bytes");
        // Every column the plan names exists in both indexes.
        assert!(columns >= 3, "{columns} columns");
        let warmed = index.warm(u64::MAX, &|| false);
        assert_eq!(
            warmed,
            Warmed {
                bytes,
                columns,
                capped: false,
                stopped: false,
            }
        );
    }

    #[test]
    fn stops_at_the_budget() {
        let index = with_files(400, 5);
        let (bytes, _) = planned(&index);
        let budget = bytes / 2;
        let warmed = index.warm(budget, &|| false);
        assert_eq!(warmed.bytes, budget, "{warmed:?}");
        assert!(warmed.capped && !warmed.stopped, "{warmed:?}");
        // No budget reads nothing.
        let none = index.warm(0, &|| false);
        assert_eq!(none.bytes, 0);
        assert!(none.capped, "{none:?}");
    }

    #[test]
    fn stops_when_asked_before_any_read() {
        let index = with_files(400, 5);
        let warmed = index.warm(u64::MAX, &|| true);
        assert_eq!(
            warmed,
            Warmed {
                bytes: 0,
                columns: 0,
                capped: false,
                stopped: true,
            }
        );
    }

    #[test]
    fn a_stop_partway_ends_it_there() {
        let index = with_files(400, 5);
        // Checked once per column and once per chunk: the third check
        // stops it, after the first column's only chunk.
        let checks = AtomicUsize::new(0);
        let stop = || checks.fetch_add(1, Ordering::SeqCst) >= 2;
        let warmed = index.warm(u64::MAX, &stop);
        assert!(warmed.stopped, "{warmed:?}");
        assert_eq!(warmed.columns, 1, "{warmed:?}");
        let first = column_handles(&index.files_searcher(), WARM[0].1).unwrap();
        assert_eq!(warmed.bytes, first[0].file_slice().len() as u64);
    }

    #[test]
    fn an_index_without_files_warms_its_id_column() {
        let index = with_files(400, 0);
        let (bytes, columns) = planned(&index);
        let warmed = index.warm(u64::MAX, &|| false);
        assert_eq!((warmed.bytes, warmed.columns), (bytes, columns));
        assert!(!warmed.capped && !warmed.stopped);
    }

    #[test]
    fn touch_covers_a_partial_last_chunk() {
        let bytes = vec![1u8; CHUNK + PAGE + 7];
        assert_eq!(touch(&bytes, &|| false), (bytes.len(), false));
        assert_eq!(touch(&[], &|| false), (0, false));
        // Stopped before the second chunk.
        let n = AtomicUsize::new(0);
        let stop = || n.fetch_add(1, Ordering::SeqCst) >= 1;
        assert_eq!(touch(&bytes, &stop), (CHUNK, true));
    }
}
