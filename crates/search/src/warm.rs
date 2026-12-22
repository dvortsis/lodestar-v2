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
//! column. So the first such search reads most of the `size` column,
//! spread over every file segment. A bound between floors
//! (`size:>700MB`) has an edge; so did every bound typed in decimal
//! units until X-files-si-floors. While an existing index is backfilled
//! with new size codes, the file index answers every size clause, on a
//! floor or not, so the warm-up runs then too. With the page
//! cache empty that's one disk read per few pages touched; at 800,000
//! synthetic torrents it was 21.2 MB of the file index's 25.6 MB of fast
//! fields, two thirds of everything the search read (the decisions
//! file has the measurement). A clause the file index selects by
//! itself also scans the torrent index's `id` column ([`crate::files`],
//! `IdsQuery`), which is small (ids grow with the documents), so it goes
//! second, before the `torrent` column, where the cap can't starve it
//! once the `size` column fits.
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
//! changes nothing on disk. Its reads take no lock; the serving index's
//! stop check takes only `current`'s mutex, briefly, once per chunk, to
//! see whether a swap retired the index. A search that needs a page the
//! warm-up hasn't reached yet reads it itself, as it always did.
//!
//! **Logs.** A column that can't be opened or read ends the warm-up with
//! `search.index_warm_failed`; the serving index logs what a warm-up
//! read as `search.index_warmed` when it ends.

use std::hint::black_box;

use tantivy::Searcher;
use tantivy::columnar::DynamicColumnHandle;

use crate::index::SearchIndex;

/// The most bytes one warm-up reads (the runner's call, X-cold-search-503).
/// The file index's `size` column was about 23 B a torrent on the
/// 800,000-torrent sample, so about 230 MB at 10M: the cap covers it
/// with room until about 45M, and at 47M (about 1.07 GB) it binds in or
/// just after that column, leaving the others unwarmed. It's page cache, not the process's own memory:
/// the kernel drops it first under pressure.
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

/// The columns warmed, in order, as (index, column, name in the logs):
/// the file index's `size` first (read whole by an off-floor size
/// bound), then the torrent index's `id` (a file clause's join, small),
/// then the file index's `torrent` (read for every matching file).
pub const WARM: [(Side, &str, &str); 3] = [
    (Side::Files, "size", "files.size"),
    (Side::Torrents, "id", "torrents.id"),
    (Side::Files, "torrent", "files.torrent"),
];

/// [`Warmed::whole`]'s columns as the logs name them: always a prefix of
/// [`WARM`], since it reads them in order.
const WHOLE: [&str; 4] = [
    "none",
    "files.size",
    "files.size,torrents.id",
    "files.size,torrents.id,files.torrent",
];

/// What a warm-up read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Warmed {
    /// Bytes of column data read.
    pub bytes: u64,
    /// Per-segment columns read whole.
    pub columns: u32,
    /// [`WARM`]'s columns read whole in every segment: its first `whole`.
    pub whole: u32,
    /// It stopped at [`WARM_AT_MOST`] (or the budget given) before the
    /// last column.
    pub capped: bool,
    /// It was stopped before the end.
    pub stopped: bool,
}

impl Warmed {
    /// The columns read whole in every segment, as the logs name them.
    pub fn whole_columns(&self) -> &'static str {
        WHOLE[(self.whole as usize).min(WHOLE.len() - 1)]
    }
}

impl SearchIndex {
    /// Reads [`WARM`]'s columns of the current snapshot into the page
    /// cache, at most `budget` bytes, checking `stop` before each chunk.
    /// The serving index runs it on a thread of its own after a start
    /// ([`crate::Serving`]); a tool can run it before a first search.
    /// A column the index doesn't have (an older schema) is skipped, and
    /// a column that can't be opened or read ends the warm-up, logged as
    /// `search.index_warm_failed`: it's only a head start, and the
    /// search that needs it reports the error.
    pub fn warm(&self, budget: u64, stop: &dyn Fn() -> bool) -> Warmed {
        let snapshots = [self.searcher(), self.files_searcher()];
        let mut warmed = Warmed::default();
        let mut left = budget;
        for (side, name, label) in WARM {
            let searcher = match side {
                Side::Torrents => &snapshots[0],
                Side::Files => &snapshots[1],
            };
            let handles = match column_handles(searcher, name) {
                Ok(handles) => handles,
                Err(e) => {
                    failed("open", label, open_error(&e));
                    return warmed;
                }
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
                let bytes = match handle.file_slice().read_bytes() {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        failed("read", label, lodestar_log::Error::io(&e));
                        return warmed;
                    }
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
            warmed.whole += 1;
        }
        warmed
    }
}

/// Logs a warm-up step that failed: `step` `open`, `read` or `start`.
pub(crate) fn failed(step: &'static str, column: &'static str, error: lodestar_log::Error<'_>) {
    lodestar_log::log_event!(
        crate::log_events::INDEX_WARM_FAILED,
        step = step,
        column = column,
        error = error
    );
}

/// Logs how a warm-up ended, `elapsed` after it started:
/// `search.index_warmed`.
pub(crate) fn ended(warmed: &Warmed, elapsed: std::time::Duration) {
    let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    lodestar_log::log_event!(
        crate::log_events::INDEX_WARMED,
        bytes = lodestar_log::Count(warmed.bytes),
        columns = warmed.whole_columns(),
        capped = warmed.capped,
        stopped = warmed.stopped,
        elapsed_ms = lodestar_log::Count(elapsed_ms)
    );
}

/// A column that couldn't be opened, by its kind: an I/O error's
/// `ErrorKind`, else `tantivy`, whose text isn't logged
/// (`log_events::error`).
fn open_error(e: &tantivy::TantivyError) -> lodestar_log::Error<'static> {
    use tantivy::TantivyError as T;
    use tantivy::directory::error::OpenReadError as R;
    match e {
        T::IoError(io) | T::OpenReadError(R::IoError { io_error: io, .. }) => {
            lodestar_log::Error::io(io)
        }
        _ => lodestar_log::Error::kind("tantivy"),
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
        for (side, name, _) in WARM {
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
                whole: 3,
                capped: false,
                stopped: false,
            }
        );
        assert_eq!(warmed.whole_columns(), WHOLE[3]);
    }

    #[test]
    fn the_logged_names_follow_the_order() {
        for (n, whole) in WHOLE.iter().enumerate() {
            let names: Vec<_> = WARM[..n].iter().map(|w| w.2).collect();
            let want = if n == 0 {
                "none".into()
            } else {
                names.join(",")
            };
            assert_eq!(*whole, want);
        }
        let mut w = Warmed::default();
        assert_eq!(w.whole_columns(), "none");
        w.whole = 1;
        assert_eq!(w.whole_columns(), "files.size");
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
                whole: 0,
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

    /// The warm-up's two events, as their text lines. This test binary's
    /// only log sink: it keeps nothing else, and every other event goes
    /// nowhere, as without a subscriber.
    fn logged() -> &'static std::sync::Mutex<Vec<String>> {
        struct Capture(std::sync::Mutex<Vec<String>>);
        impl lodestar_log::Sink for Capture {
            fn record(&self, r: &lodestar_log::Record<'_>) {
                if r.event.id.starts_with("search.index_warm") {
                    let line = r.text(lodestar_log::Mask::PRIVATE, None);
                    self.0
                        .lock()
                        .unwrap()
                        .push(format!("{} {line}", r.event.id));
                }
            }
        }
        static CAPTURE: std::sync::OnceLock<Capture> = std::sync::OnceLock::new();
        static SET: std::sync::Once = std::sync::Once::new();
        let capture = CAPTURE.get_or_init(|| Capture(std::sync::Mutex::new(Vec::new())));
        SET.call_once(|| lodestar_log::set_sink(capture).expect("this binary's only sink"));
        &capture.0
    }

    /// The lines logged so far that contain `needle`. Other tests' starts
    /// log too, so a test looks for values only it logs.
    fn lines_with(needle: &str) -> Vec<String> {
        let lines = logged().lock().unwrap();
        lines
            .iter()
            .filter(|l| l.contains(needle))
            .cloned()
            .collect()
    }

    #[test]
    fn the_end_is_logged_with_what_it_read() {
        logged();
        let warmed = Warmed {
            bytes: 987_654_321_001,
            columns: 4,
            whole: 1,
            capped: true,
            stopped: false,
        };
        ended(&warmed, std::time::Duration::from_micros(4_321_987));
        let found = lines_with("987654321001");
        assert_eq!(
            found,
            [format!(
                "search.index_warmed {} bytes=987654321001 columns=files.size \
                 capped=true stopped=false elapsed_ms=4321",
                crate::log_events::INDEX_WARMED::EVENT.message
            )]
        );
    }

    #[test]
    fn a_failed_step_is_logged_with_its_column_and_kind() {
        logged();
        failed(
            "read",
            "files.torrent",
            lodestar_log::Error::kind("test:warm_read"),
        );
        let found = lines_with("test:warm_read");
        assert_eq!(
            found,
            [format!(
                "search.index_warm_failed {} step=read column=files.torrent error=test:warm_read",
                crate::log_events::INDEX_WARM_FAILED::EVENT.message
            )]
        );
    }

    /// An open that fails on I/O logs the I/O error's kind; any other
    /// Tantivy error logs only `tantivy`, never its text.
    #[test]
    fn an_open_error_logs_its_kind_without_its_text() {
        use std::io::{Error as IoError, ErrorKind};
        use std::sync::Arc;
        use tantivy::TantivyError as T;
        use tantivy::directory::error::OpenReadError as R;
        let denied = || Arc::new(IoError::from(ErrorKind::PermissionDenied));
        let kind = |e: T| open_error(&e).to_string();
        assert_eq!(kind(T::IoError(denied())), "io:PermissionDenied");
        let read = R::IoError {
            io_error: denied(),
            filepath: "secret/path".into(),
        };
        assert_eq!(kind(T::OpenReadError(read)), "io:PermissionDenied");
        let missing = R::FileDoesNotExist("secret/path".into());
        assert_eq!(kind(T::OpenReadError(missing)), "tantivy");
        assert_eq!(kind(T::InvalidArgument("secret".into())), "tantivy");
    }
}
