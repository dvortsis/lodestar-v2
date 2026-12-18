//! The parsed-title FST (§8, B7): every effective and alternative title
//! in the store, deduplicated case-insensitively, with how many torrents
//! carry it in each visibility class, so typeahead can complete a title
//! by prefix and rank by frequency without touching the index.
//!
//! **Shape.** One [`Map`] from `fold(title) \0 display` to four 16-bit
//! counts (saturating), one per class: neither Adult nor hidden by a
//! filter rule, Adult, hidden, both. A request adds up the classes its
//! visibility shows, so a title only Adult or hidden torrents carry has
//! a count of 0 there and is never offered. `display` is the spelling
//! most torrents use.
//!
//! **Ranking.** A prefix with at most [`SCAN_CAP`] titles is ranked by
//! scanning its range. Above that, the best [`TOP`] per visibility are
//! precomputed at build time ("big" prefixes): every prefix whose range
//! is larger than the cap is one, so a lookup never scans more than the
//! cap.
//!
//! **Rebuilds** run on a thread of their own, never on the commit path:
//! the live indexer reports each commit ([`Titles::committed`]), and the
//! builder rebuilds from a read-only store connection at most once per
//! [`MIN_INTERVAL`] (or ten build times, if longer), and not while the
//! live indexer has a backlog (an import's drain): then once it has
//! caught up. The set belongs to one [`SearchIndex`](crate::SearchIndex),
//! so an index swap starts a new one for the new directory. A restart
//! rebuilds it, and until a build finishes there are no title
//! suggestions.
//!
//! **Memory** (X-import-drain-memory). A directory index's set is a file
//! in [`TITLES_DIR`] beside it, memory-mapped, so only the pages lookups
//! touch are resident. The build holds at most about [`RUN_BYTES`] of
//! spellings: it sorts them into runs spilled to that folder, merges the
//! runs straight into the file, and computes the precomputed rankings in
//! the same pass. The file is a cache, never a source of truth: each
//! build writes a new generation, checked as it's mapped (a bad file
//! fails the build, which keeps the old set and tries again), and the
//! old one is removed once nothing maps it. Each build first sweeps what
//! a crashed or failed build left.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lodestar_classify::{ContentType, Record};
use lodestar_store::{Store, StoreConfig, flags};
use tantivy::directory::{Directory, MmapDirectory, OwnedBytes};
use tantivy_fst::{IntoStreamer, Map, MapBuilder, Streamer};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::index::{Error, Result};

/// Titles a lookup scans at most; wider prefixes are precomputed.
pub const SCAN_CAP: usize = 4096;
/// Titles kept per precomputed prefix and visibility.
pub const TOP: usize = 24;
/// The least time between rebuilds.
pub const MIN_INTERVAL: Duration = Duration::from_secs(60);
/// Titles longer than this (folded, in bytes) aren't offered: they're
/// junk names more than titles anyone types.
const MAX_TITLE_BYTES: usize = 160;
/// Records read per query while building.
const READ_CHUNK: usize = if cfg!(test) { 3 } else { 20_000 };
/// The folder beside an index that holds its title sets and the runs of
/// a build in progress.
pub const TITLES_DIR: &str = "titles";
/// A build's runs folder, and a set file, are named for their generation.
const BUILD_PREFIX: &str = "build-";
const SET_PREFIX: &str = "set-";
const SET_SUFFIX: &str = ".fst";

/// What a request may see: which classes its counts add up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    pub adult: bool,
    pub hidden: bool,
}

impl Shown {
    fn combo(self) -> usize {
        usize::from(self.adult) | (usize::from(self.hidden) << 1)
    }
}

/// Class of a torrent: bit 0 Adult, bit 1 hidden.
fn class(adult: bool, hidden: bool) -> usize {
    usize::from(adult) | (usize::from(hidden) << 1)
}

fn pack(counts: [u32; 4]) -> u64 {
    counts
        .iter()
        .enumerate()
        .fold(0, |p, (i, c)| p | (u64::from((*c).min(0xFFFF)) << (16 * i)))
}

/// Torrents a packed entry counts under the visibility `combo`: the
/// classes that are subsets of it.
fn visible(packed: u64, combo: usize) -> u32 {
    (0..4)
        .filter(|c| c & !combo == 0)
        .map(|c| ((packed >> (16 * c)) & 0xFFFF) as u32)
        .sum()
}

/// Folds text for matching: NFKD with marks removed, lowercase, and
/// every run of anything but letters and digits as one space, trimmed.
/// With `open_end`, a trailing separator is kept as one space, so a
/// prefix ending in a space only matches at a word boundary.
pub fn fold(s: &str, open_end: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut gap = false;
    for c in s.nfkd().filter(|c| !is_combining_mark(*c)) {
        if c.is_alphanumeric() {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.extend(c.to_lowercase());
        } else {
            gap = true;
        }
    }
    if open_end && gap && !out.is_empty() {
        out.push(' ');
    }
    out
}

/// A title offered for a prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Title {
    /// As most torrents spell it.
    pub display: String,
    /// Torrents with it that the request may see.
    pub count: u32,
}

/// The titles of one build.
pub struct TitleSet {
    /// In memory, or mapped from [`TitleSet::file`].
    fst: Map<OwnedBytes>,
    /// Precomputed rankings: folded prefix → per visibility, indexes
    /// into `pinned`.
    big: HashMap<Box<str>, [Box<[u32]>; 4]>,
    pinned: Vec<(Box<str>, u64)>,
    torrents: u64,
    took: Duration,
    /// The set's file, for a set built in a folder. Declared last, so the
    /// mapping above is dropped before the file is removed (Windows
    /// refuses to remove a mapped file).
    file: Option<SetFile>,
}

impl std::fmt::Debug for TitleSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TitleSet")
            .field("titles", &self.len())
            .field("torrents", &self.torrents)
            .field("bytes", &self.memory_bytes())
            .finish()
    }
}

/// One spelling of a title while building: `fold \0 display`, the
/// final key's form, so the build holds each spelling once.
type Spelling = Box<[u8]>;

/// One title as the set holds it: its key (the spelling most torrents
/// use), the folded part's length and the packed counts.
type Entry = (Spelling, usize, u64);

/// Spellings a build holds in memory before it sorts them into a run and
/// spills it, so a build's memory is about this much whatever the
/// store's size (X-import-drain-memory).
const RUN_BYTES: usize = if cfg!(test) { 512 } else { 32 << 20 };
/// What one held spelling costs beside its bytes (its box, its counts
/// and its map slot), counted against [`RUN_BYTES`].
const ENTRY_OVERHEAD: usize = 56;

/// The set file: this header, then the FST. The header is the magic,
/// the format version, the FST's CRC32, the title count and the FST's
/// length, little-endian.
const MAGIC: &[u8; 8] = b"LDSTITLE";
const FORMAT: u32 = 1;
const HEADER: usize = 32;
/// The longest spelling a run holds (its folded part is at most
/// [`MAX_TITLE_BYTES`]; this bounds the display spelling). A longer one is
/// left out, as a title that long is junk, and a run claiming one is
/// corrupt rather than an allocation of up to 4 GiB.
const MAX_SPELLING: usize = 4096;

impl TitleSet {
    /// Every title in `store`, built in memory (tests and RAM indexes).
    pub fn build(store: &Store) -> Result<TitleSet> {
        TitleSet::build_in(store, None)
    }

    /// Every title in `store`. With `dir`, the build spills its sorted
    /// runs there and the set is a file there, memory-mapped: the build
    /// holds about [`RUN_BYTES`] and the set only its precomputed
    /// rankings, whatever the store's size. A failed build removes what
    /// it wrote.
    pub fn build_in(store: &Store, dir: Option<&Path>) -> Result<TitleSet> {
        TitleSet::build_with_runs(store, dir, RUN_BYTES)
    }

    /// [`TitleSet::build_in`] with runs of `run_bytes`, so the bench
    /// (`mem-titles`) spans many runs on a small store.
    #[doc(hidden)]
    pub fn build_with_runs(
        store: &Store,
        dir: Option<&Path>,
        run_bytes: usize,
    ) -> Result<TitleSet> {
        let started = Instant::now();
        let adult = ContentType::Adult.code();
        let mut work = Work::new(dir).map_err(Error::Io)?;
        let mut runs: Vec<Run> = Vec::new();
        let mut held: HashMap<Spelling, [u32; 4]> = HashMap::new();
        let mut held_bytes = 0usize;
        let mut torrents = 0u64;
        let mut seen: Vec<String> = Vec::new();
        // In chunks by id, each its own read: one statement over the whole
        // table would hold a read transaction for the whole build, and
        // with it every WAL checkpoint.
        //
        // Not one the core gate holds back: no title of it. The ids it
        // serves are bounded here too, so a chunk never reads past them.
        let bound = store.core_gate_progress()?.map_or(i64::MAX, |g| g.after);
        let mut stmt = store
            .connection()
            .prepare_cached(&format!(
                "SELECT p.torrent_id, t.flags, t.content_type, p.data
                 FROM torrent_parsed p JOIN torrents t ON t.id = p.torrent_id
                 WHERE p.torrent_id > ?1 AND p.torrent_id <= ?3 AND {}
                 ORDER BY p.torrent_id LIMIT ?2",
                lodestar_store::CORE_GATE_SQL
            ))
            .map_err(lodestar_store::Error::from)?;
        let mut after = 0i64;
        loop {
            let mut rows = stmt
                .query(lodestar_store::rusqlite::params![
                    after,
                    READ_CHUNK as i64,
                    bound
                ])
                .map_err(lodestar_store::Error::from)?;
            let mut read = 0;
            while let Some(row) = rows.next().map_err(lodestar_store::Error::from)? {
                read += 1;
                after = row.get(0).map_err(lodestar_store::Error::from)?;
                let flags: i64 = row.get(1).map_err(lodestar_store::Error::from)?;
                let ct: Option<u8> = row.get(2).map_err(lodestar_store::Error::from)?;
                let data: Vec<u8> = row.get(3).map_err(lodestar_store::Error::from)?;
                // Not served while it waits to be judged: no title of it.
                if flags & flags::UNSERVED != 0 {
                    continue;
                }
                let Ok(record) = Record::decode(&data) else {
                    continue;
                };
                torrents += 1;
                let c = class(ct == Some(adult), flags & flags::HIDDEN != 0);
                seen.clear();
                let titles = record
                    .release("title")
                    .into_iter()
                    .chain(record.release_all("alt"));
                for title in titles {
                    let key = fold(title, false);
                    if key.is_empty() || key.len() > MAX_TITLE_BYTES || seen.contains(&key) {
                        continue;
                    }
                    let display = title.split_whitespace().collect::<Vec<_>>().join(" ");
                    if key.len() + 1 + display.len() > MAX_SPELLING {
                        continue;
                    }
                    let mut k = Vec::with_capacity(key.len() + 1 + display.len());
                    k.extend_from_slice(key.as_bytes());
                    k.push(0);
                    k.extend_from_slice(display.as_bytes());
                    let counts = match held.entry(k.into_boxed_slice()) {
                        std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                        std::collections::hash_map::Entry::Vacant(v) => {
                            held_bytes += v.key().len() + ENTRY_OVERHEAD;
                            v.insert([0; 4])
                        }
                    };
                    counts[c] = counts[c].saturating_add(1);
                    seen.push(key);
                }
                if held_bytes >= run_bytes {
                    runs.push(work.spill(&mut held).map_err(Error::Io)?);
                    held_bytes = 0;
                }
            }
            if read < READ_CHUNK {
                break;
            }
        }
        drop(stmt);
        if !held.is_empty() || runs.is_empty() {
            runs.push(work.spill(&mut held).map_err(Error::Io)?);
        }
        drop(held);
        let (fst, file, (big, pinned)) = assemble(&mut work, runs)?;
        Ok(TitleSet {
            fst,
            big,
            pinned,
            torrents,
            took: started.elapsed(),
            file,
        })
    }

    /// Distinct titles.
    pub fn len(&self) -> usize {
        self.fst.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fst.is_empty()
    }

    /// Torrents with a readable record when it was built.
    pub fn torrents(&self) -> u64 {
        self.torrents
    }

    /// How long the build took.
    pub fn took(&self) -> Duration {
        self.took
    }

    /// Memory held, in bytes (the precomputed rankings and the titles
    /// they name, and the FST when it isn't a mapped file), for the
    /// budget (§3).
    pub fn memory_bytes(&self) -> usize {
        let fst = if self.file.is_some() {
            0
        } else {
            self.fst.as_fst().size()
        };
        let big: usize = self
            .big
            .iter()
            .map(|(k, lists)| {
                k.len() + 16 + lists.iter().map(|l| l.len() * 4 + 16).sum::<usize>() + 32
            })
            .sum();
        let pinned: usize = self.pinned.iter().map(|(d, _)| d.len() + 24).sum();
        fst + big + pinned
    }

    /// The titles starting with the folded `prefix` that `shown` may
    /// see, most torrents first (then by folded title), at most `limit`.
    pub fn lookup(&self, prefix: &str, shown: Shown, limit: usize) -> Vec<Title> {
        if prefix.is_empty() || limit == 0 {
            return Vec::new();
        }
        let combo = shown.combo();
        if let Some(lists) = self.big.get(prefix) {
            return lists[combo]
                .iter()
                .take(limit)
                .map(|&i| {
                    let (display, packed) = &self.pinned[i as usize];
                    Title {
                        display: display.to_string(),
                        count: visible(*packed, combo),
                    }
                })
                .collect();
        }
        let mut found: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut stream = self.fst.range().ge(prefix.as_bytes()).into_stream();
        let mut scanned = 0;
        while let Some((key, packed)) = stream.next() {
            if !key.starts_with(prefix.as_bytes()) || scanned == SCAN_CAP {
                break;
            }
            scanned += 1;
            let n = visible(packed, combo);
            if n > 0 {
                found.push((n, key.to_vec()));
            }
        }
        found.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        found
            .into_iter()
            .take(limit)
            .filter_map(|(count, key)| {
                let at = key.iter().position(|b| *b == 0)?;
                Some(Title {
                    display: String::from_utf8(key[at + 1..].to_vec()).ok()?,
                    count,
                })
            })
            .collect()
    }
}

/// A set's parts from its runs: they're merged in key order, grouped into
/// titles and streamed into the FST and the precomputed rankings.
fn assemble(
    work: &mut Work,
    runs: Vec<Run>,
) -> Result<(Map<OwnedBytes>, Option<SetFile>, Rankings)> {
    let mut merge = Merge::new(runs).map_err(Error::Io)?;
    let mut sink = Sink::new(work)?;
    let mut group = Grouper::default();
    let mut big = BigBuilder::default();
    let mut titles = 0u64;
    let mut emit = |e: Entry| -> Result<()> {
        sink.insert(&e.0, e.2)?;
        titles += 1;
        big.push(&e);
        Ok(())
    };
    while let Some((key, counts)) = merge.next().map_err(Error::Io)? {
        if let Some(e) = group.push(key, counts) {
            emit(e)?;
        }
    }
    if let Some(e) = group.finish() {
        emit(e)?;
    }
    drop(merge);
    let rankings = big.finish();
    let (fst, file) = sink.finish(work, titles)?;
    Ok((fst, file, rankings))
}

/// The precomputed rankings: prefix → per visibility, indexes into the
/// pinned titles.
type Rankings = (HashMap<Box<str>, [Box<[u32]>; 4]>, Vec<(Box<str>, u64)>);

fn fst_error(e: tantivy_fst::Error) -> Error {
    Error::Io(std::io::Error::other(e.to_string()))
}

fn folded_len(k: &[u8]) -> usize {
    k.iter().position(|b| *b == 0).unwrap_or(k.len())
}

/// Groups the spellings of each title, in key order, into one entry: the
/// counts added up and the most used spelling kept (the first in byte
/// order on a tie). Spellings of a title are adjacent, sharing the
/// folded key.
#[derive(Default)]
struct Grouper {
    group: Option<(Spelling, u32, [u32; 4])>,
}

impl Grouper {
    /// Takes the next spelling; returns the previous title once it's done.
    fn push(&mut self, key: Spelling, counts: [u32; 4]) -> Option<Entry> {
        let n: u32 = counts.iter().fold(0u32, |a, c| a.saturating_add(*c));
        if let Some((best, best_n, total)) = &mut self.group
            && best[..folded_len(best)] == key[..folded_len(&key)]
        {
            for (t, c) in total.iter_mut().zip(counts) {
                *t = t.saturating_add(c);
            }
            if n > *best_n {
                *best = key;
                *best_n = n;
            }
            return None;
        }
        self.group.replace((key, n, counts)).map(Self::entry)
    }

    /// The last title.
    fn finish(&mut self) -> Option<Entry> {
        self.group.take().map(Self::entry)
    }

    fn entry((key, _, counts): (Spelling, u32, [u32; 4])) -> Entry {
        let folded = folded_len(&key);
        (key, folded, pack(counts))
    }
}

/// One sorted run of spellings: `[u32 key length][key][4 × u32 counts]`
/// per spelling, little-endian, in key order, each key once.
enum Run {
    Mem(Vec<u8>),
    File(PathBuf),
}

/// What one build writes, in its folder: a runs folder, removed when the
/// build ends however it ends, and the set file, removed too unless the
/// build hands it to its set. Without a folder, everything is in memory.
struct Work {
    runs: Option<PathBuf>,
    set: Option<PathBuf>,
    spilled: usize,
}

impl Work {
    fn new(dir: Option<&Path>) -> std::io::Result<Work> {
        let Some(dir) = dir else {
            return Ok(Work {
                runs: None,
                set: None,
                spilled: 0,
            });
        };
        std::fs::create_dir_all(dir)?;
        let generation = generation();
        let runs = dir.join(format!("{BUILD_PREFIX}{generation}"));
        std::fs::create_dir(&runs)?;
        Ok(Work {
            runs: Some(runs),
            set: Some(dir.join(format!("{SET_PREFIX}{generation}{SET_SUFFIX}"))),
            spilled: 0,
        })
    }

    /// Sorts the held spellings into a run, emptying `held`.
    fn spill(&mut self, held: &mut HashMap<Spelling, [u32; 4]>) -> std::io::Result<Run> {
        let mut sorted: Vec<(Spelling, [u32; 4])> = held.drain().collect();
        sorted.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let write = |w: &mut dyn Write| -> std::io::Result<()> {
            for (key, counts) in &sorted {
                let len = u32::try_from(key.len()).map_err(std::io::Error::other)?;
                w.write_all(&len.to_le_bytes())?;
                w.write_all(key)?;
                for c in counts {
                    w.write_all(&c.to_le_bytes())?;
                }
            }
            Ok(())
        };
        let Some(runs) = &self.runs else {
            let mut buf = Vec::new();
            write(&mut buf)?;
            return Ok(Run::Mem(buf));
        };
        let path = runs.join(format!("run-{}", self.spilled));
        self.spilled += 1;
        let mut w = BufWriter::new(File::create(&path)?);
        write(&mut w)?;
        w.into_inner().map_err(|e| e.into_error())?;
        Ok(Run::File(path))
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if let Some(runs) = &self.runs {
            let _ = std::fs::remove_dir_all(runs);
        }
        if let Some(set) = &self.set {
            let _ = std::fs::remove_file(set);
        }
    }
}

/// A process-unique name for a build's files.
fn generation() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{:x}-{nanos:x}-{:x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Removes what earlier builds left in `dir` (runs and sets of a crashed
/// or failed build, sets a mapping kept from being deleted), except
/// `keep`. What can't be removed yet stays for the next sweep.
fn sweep(dir: &Path, keep: Option<&Path>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        if Some(path.as_path()) == keep {
            continue;
        }
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(BUILD_PREFIX) {
            let _ = std::fs::remove_dir_all(&path);
        } else if name.starts_with(SET_PREFIX) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Reads one run back.
struct RunReader(Box<dyn Read + Send>);

impl RunReader {
    fn open(run: Run) -> std::io::Result<RunReader> {
        Ok(RunReader(match run {
            Run::Mem(buf) => Box::new(std::io::Cursor::new(buf)),
            Run::File(path) => Box::new(BufReader::new(File::open(path)?)),
        }))
    }

    fn next(&mut self) -> std::io::Result<Option<(Spelling, [u32; 4])>> {
        // Only a clean end, between spellings, ends the run.
        let mut len = [0u8; 4];
        let mut got = 0;
        while got < len.len() {
            match self.0.read(&mut len[got..])? {
                0 if got == 0 => return Ok(None),
                0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                n => got += n,
            }
        }
        let len = u32::from_le_bytes(len) as usize;
        if len > MAX_SPELLING {
            return Err(std::io::Error::other("title run: spelling too long"));
        }
        let mut key = vec![0u8; len];
        self.0.read_exact(&mut key)?;
        let mut counts = [0u32; 4];
        for c in &mut counts {
            let mut b = [0u8; 4];
            self.0.read_exact(&mut b)?;
            *c = u32::from_le_bytes(b);
        }
        Ok(Some((key.into_boxed_slice(), counts)))
    }
}

/// The runs merged into one stream in key order, each spelling once
/// with its counts added up across the runs.
struct Merge {
    readers: Vec<RunReader>,
    counts: Vec<[u32; 4]>,
    heads: BinaryHeap<Reverse<(Spelling, usize)>>,
}

impl Merge {
    fn new(runs: Vec<Run>) -> std::io::Result<Merge> {
        let mut m = Merge {
            readers: Vec::with_capacity(runs.len()),
            counts: vec![[0; 4]; runs.len()],
            heads: BinaryHeap::with_capacity(runs.len()),
        };
        for run in runs {
            m.readers.push(RunReader::open(run)?);
            m.advance(m.readers.len() - 1)?;
        }
        Ok(m)
    }

    fn advance(&mut self, i: usize) -> std::io::Result<()> {
        if let Some((key, counts)) = self.readers[i].next()? {
            self.counts[i] = counts;
            self.heads.push(Reverse((key, i)));
        }
        Ok(())
    }

    fn next(&mut self) -> std::io::Result<Option<(Spelling, [u32; 4])>> {
        let Some(Reverse((key, i))) = self.heads.pop() else {
            return Ok(None);
        };
        let mut total = self.counts[i];
        self.advance(i)?;
        while let Some(Reverse((k, j))) = self.heads.peek()
            && *k == key
        {
            let j = *j;
            self.heads.pop();
            for (t, c) in total.iter_mut().zip(self.counts[j]) {
                *t = t.saturating_add(c);
            }
            self.advance(j)?;
        }
        Ok(Some((key, total)))
    }
}

/// Where the FST goes: memory, or the set file after its header.
enum Sink {
    Mem(MapBuilder<Vec<u8>>),
    File(MapBuilder<Crc<BufWriter<File>>>),
}

/// A writer that checksums what goes through it (the FST, for the
/// header).
struct Crc<W> {
    inner: W,
    crc: crc32fast::Hasher,
}

impl<W: Write> Write for Crc<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.crc.update(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
thread_local! {
    /// Tests only: the build's FST write fails after this many titles.
    static FAIL_AFTER: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

impl Sink {
    fn new(work: &Work) -> Result<Sink> {
        Ok(match &work.set {
            None => Sink::Mem(MapBuilder::memory()),
            Some(path) => {
                let mut w = BufWriter::new(File::create(path).map_err(Error::Io)?);
                w.write_all(&[0; HEADER]).map_err(Error::Io)?;
                let w = Crc {
                    inner: w,
                    crc: crc32fast::Hasher::new(),
                };
                Sink::File(MapBuilder::new(w).map_err(fst_error)?)
            }
        })
    }

    fn insert(&mut self, key: &[u8], value: u64) -> Result<()> {
        #[cfg(test)]
        if FAIL_AFTER.with(|f| {
            let left = f.get();
            f.set(left.map(|n| n.saturating_sub(1)));
            left == Some(0)
        }) {
            return Err(Error::Io(std::io::Error::other("test: disk full")));
        }
        match self {
            Sink::Mem(b) => b.insert(key, value),
            Sink::File(b) => b.insert(key, value),
        }
        .map_err(fst_error)
    }

    /// Finishes the FST: in memory, or written out (header last, then
    /// synced to disk) and mapped back, its file handed to the set.
    fn finish(self, work: &mut Work, titles: u64) -> Result<(Map<OwnedBytes>, Option<SetFile>)> {
        let b = match self {
            Sink::Mem(b) => {
                let bytes = OwnedBytes::new(b.into_inner().map_err(fst_error)?);
                return Ok((open_fst(bytes)?, None));
            }
            Sink::File(b) => b,
        };
        let Crc { inner, crc } = b.into_inner().map_err(fst_error)?;
        let mut file = inner.into_inner().map_err(|e| Error::Io(e.into_error()))?;
        let fst_len = file.stream_position().map_err(Error::Io)? - HEADER as u64;
        file.seek(SeekFrom::Start(0)).map_err(Error::Io)?;
        file.write_all(&header(crc.finalize(), titles, fst_len))
            .map_err(Error::Io)?;
        file.sync_all().map_err(Error::Io)?;
        drop(file);
        let path = work.set.take().expect("a file sink has its path");
        // Handed over first: if the open fails, the guard removes it.
        let file = SetFile(path);
        Ok((open_set(&file.0)?, Some(file)))
    }
}

fn header(crc: u32, titles: u64, fst_len: u64) -> [u8; HEADER] {
    let mut h = [0u8; HEADER];
    h[..8].copy_from_slice(MAGIC);
    h[8..12].copy_from_slice(&FORMAT.to_le_bytes());
    h[12..16].copy_from_slice(&crc.to_le_bytes());
    h[16..24].copy_from_slice(&titles.to_le_bytes());
    h[24..32].copy_from_slice(&fst_len.to_le_bytes());
    h
}

fn open_fst(bytes: OwnedBytes) -> Result<Map<OwnedBytes>> {
    Ok(Map::from(
        tantivy_fst::raw::Fst::new(bytes).map_err(fst_error)?,
    ))
}

/// Maps a set file, checking its header, its length, its checksum and
/// its title count. A missing, short, foreign, damaged or mismatched file
/// is an error, so the builder keeps the set it has and tries again
/// later. The checks read the file through buffered reads, not the map,
/// so checking it doesn't make it resident.
fn open_set(path: &Path) -> Result<Map<OwnedBytes>> {
    let bad = || Error::Corrupt("title set file");
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(bad());
    };
    let mut file = BufReader::with_capacity(64 << 10, File::open(path).map_err(Error::Io)?);
    let len = file.get_ref().metadata().map_err(Error::Io)?.len();
    let mut h = [0u8; HEADER];
    if len < HEADER as u64 || file.read_exact(&mut h).is_err() {
        return Err(bad());
    }
    let word = |at: usize| u64::from_le_bytes(h[at..at + 8].try_into().expect("8 bytes"));
    if &h[..8] != MAGIC || h[8..12] != FORMAT.to_le_bytes() || word(24) != len - HEADER as u64 {
        return Err(bad());
    }
    let mut crc = crc32fast::Hasher::new();
    let mut read = 0u64;
    loop {
        let chunk = file.fill_buf().map_err(Error::Io)?;
        if chunk.is_empty() {
            break;
        }
        crc.update(chunk);
        read += chunk.len() as u64;
        let n = chunk.len();
        file.consume(n);
    }
    if read != len - HEADER as u64 || crc.finalize().to_le_bytes() != h[12..16] {
        return Err(bad());
    }
    drop(file);
    let all = MmapDirectory::open(dir)?
        .open_read(Path::new(name))
        .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?
        .read_bytes()
        .map_err(Error::Io)?;
    // The file changed between the check and the map: not ours to serve.
    if all.len() as u64 != len {
        return Err(bad());
    }
    let fst = open_fst(all.slice(HEADER..all.len()))?;
    if fst.len() as u64 != word(16) {
        return Err(bad());
    }
    Ok(fst)
}

/// A set's file, removed once the set (and with it the mapping) is gone.
struct SetFile(PathBuf);

impl Drop for SetFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// One precomputed-ranking candidate, ordered worst last, so a heap's
/// top is its worst: fewest torrents, then latest in key order.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Top {
    fewer: Reverse<u32>,
    ord: u64,
    title: Rc<(Box<str>, u64)>,
}

/// A prefix of the current title: its length in bytes, the titles under
/// it so far and its best per visibility.
struct Open {
    len: usize,
    count: usize,
    tops: [BinaryHeap<Top>; 4],
}

/// The precomputed rankings (every folded prefix, in whole chars, that
/// more than [`SCAN_CAP`] titles share, with its best [`TOP`] per
/// visibility), from the entries in key order. It holds only the
/// prefixes of the current title, so its memory is bounded by the
/// longest title and the rankings it keeps.
#[derive(Default)]
struct BigBuilder {
    current: Vec<u8>,
    open: Vec<Open>,
    ord: u64,
    big: HashMap<Box<str>, [Box<[u32]>; 4]>,
    pinned: Vec<(Box<str>, u64)>,
    pin_of: HashMap<u64, u32>,
}

impl BigBuilder {
    fn push(&mut self, (key, folded, packed): &Entry) {
        let f = &key[..*folded];
        let common = self
            .current
            .iter()
            .zip(f)
            .take_while(|(a, b)| a == b)
            .count();
        // Prefixes of the last title that this one doesn't share are done.
        while self.open.last().is_some_and(|o| o.len > common) {
            let o = self.open.pop().expect("checked");
            self.close(o);
        }
        let from = self.open.last().map_or(0, |o| o.len);
        self.current.clear();
        self.current.extend_from_slice(f);
        let text = String::from_utf8_lossy(f);
        for (i, c) in text.char_indices() {
            let len = i + c.len_utf8();
            if len > from {
                self.open.push(Open {
                    len,
                    count: 0,
                    tops: Default::default(),
                });
            }
        }
        let visible: [u32; 4] = std::array::from_fn(|combo| visible(*packed, combo));
        let mut title: Option<Rc<(Box<str>, u64)>> = None;
        for o in &mut self.open {
            o.count += 1;
            for (heap, &v) in o.tops.iter_mut().zip(&visible) {
                if v == 0 {
                    continue;
                }
                let full = heap.len() >= TOP;
                // A later title ties worse, so it must beat the worst.
                if full && heap.peek().is_some_and(|w| w.fewer.0 >= v) {
                    continue;
                }
                let title = title
                    .get_or_insert_with(|| {
                        let display = String::from_utf8_lossy(key.get(folded + 1..).unwrap_or(&[]));
                        Rc::new((display.into(), *packed))
                    })
                    .clone();
                if full {
                    heap.pop();
                }
                heap.push(Top {
                    fewer: Reverse(v),
                    ord: self.ord,
                    title,
                });
            }
        }
        self.ord += 1;
    }

    fn close(&mut self, o: Open) {
        if o.count <= SCAN_CAP {
            return;
        }
        let prefix: Box<str> = String::from_utf8_lossy(&self.current[..o.len]).into();
        let (pinned, pin_of) = (&mut self.pinned, &mut self.pin_of);
        let lists = o.tops.map(|heap| {
            heap.into_sorted_vec()
                .into_iter()
                .map(|t| {
                    *pin_of.entry(t.ord).or_insert_with(|| {
                        pinned.push((t.title.0.clone(), t.title.1));
                        (pinned.len() - 1) as u32
                    })
                })
                .collect()
        });
        self.big.insert(prefix, lists);
    }

    fn finish(mut self) -> Rankings {
        while let Some(o) = self.open.pop() {
            self.close(o);
        }
        (self.big, self.pinned)
    }
}

/// The title set of one index, rebuilt in the background as it commits.
pub struct Titles {
    current: RwLock<Option<Arc<TitleSet>>>,
    state: Mutex<State>,
    /// Signalled when a build ends ([`Titles::close`] waits on it).
    idle: Condvar,
    /// Set by [`Titles::close`]; a builder waiting out its interval
    /// waits on it, so a close ends that wait at once. Shared with the
    /// builder, which holds the titles only weakly while it waits.
    wake: Arc<Wake>,
    /// Where its sets are built ([`TITLES_DIR`] beside a directory
    /// index); `None` builds them in memory (a RAM index).
    dir: Option<PathBuf>,
    /// Tests only: background builds that failed.
    #[cfg(test)]
    failures: AtomicU64,
    /// Tests only: holds each background build at its start until a
    /// message (or the sender's drop), and says when one is held.
    #[cfg(test)]
    hold: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    #[cfg(test)]
    held: std::sync::atomic::AtomicBool,
    /// Tests only: holds the builder after a build ends, before it waits
    /// out its interval, until a message (or the sender's drop), and says
    /// when it's held there.
    #[cfg(test)]
    hold_after: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    #[cfg(test)]
    held_after: std::sync::atomic::AtomicBool,
}

/// [`Titles::close`]'s flag for a builder waiting out its interval. The
/// flag lives under the mutex the condvar waits on, so a close can't
/// land between the builder's check and its wait unseen.
#[derive(Default)]
struct Wake {
    closed: Mutex<bool>,
    cv: Condvar,
}

impl Wake {
    fn close(&self) {
        *self.closed.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.cv.notify_all();
    }

    /// Waits `pause`, or less once closed; spurious wake-ups wait on.
    fn pause(&self, pause: Duration) {
        let closed = self.closed.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self
            .cv
            .wait_timeout_while(closed, pause, |closed| !*closed)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

struct State {
    /// The store to build from (its path), once the live indexer says.
    source: Option<PathBuf>,
    /// Commits since the last build started.
    dirty: bool,
    /// The live indexer has a backlog (a drain): builds wait until it's
    /// caught up, and the commits meanwhile keep the set dirty.
    behind: bool,
    /// A builder thread is running (building or waiting out the
    /// interval).
    running: bool,
    /// A background build is under way: it may be writing in the
    /// titles folder.
    building: bool,
    /// [`Titles::close`] was called: no build starts again.
    closed: bool,
    interval: Duration,
}

impl Default for Titles {
    fn default() -> Self {
        Titles {
            current: RwLock::new(None),
            state: Mutex::new(State {
                source: None,
                dirty: false,
                behind: false,
                running: false,
                building: false,
                closed: false,
                interval: MIN_INTERVAL,
            }),
            idle: Condvar::new(),
            wake: Arc::default(),
            dir: None,
            #[cfg(test)]
            failures: AtomicU64::new(0),
            #[cfg(test)]
            hold: Mutex::new(None),
            #[cfg(test)]
            held: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            hold_after: Mutex::new(None),
            #[cfg(test)]
            held_after: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

/// A builder waiting out its interval exits now rather than when the
/// wait would have ended: there's nothing left for it to build.
impl Drop for Titles {
    fn drop(&mut self) {
        self.wake.close();
    }
}

impl std::fmt::Debug for Titles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Titles")
            .field("current", &self.current())
            .finish_non_exhaustive()
    }
}

impl Titles {
    /// Title sets built in `dir` (the index's [`TITLES_DIR`]). What an
    /// earlier run left there is swept first, before anything maps or
    /// serves it: a set is never reused across starts, so a crashed run's
    /// file (and the titles in it) never outlives the next start.
    pub fn at(dir: PathBuf) -> Titles {
        sweep(&dir, None);
        let mut titles = Titles::default();
        titles.dir = Some(dir);
        titles
    }

    /// The latest build, if one has finished.
    pub fn current(&self) -> Option<Arc<TitleSet>> {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Builds from `store` now, on this thread (tests and tools; the
    /// server rebuilds in the background).
    pub fn rebuild_from(&self, store: &Store) -> Result<()> {
        let set = self.build(store)?;
        self.set(set);
        Ok(())
    }

    /// A new set from `store`, in this index's folder, after sweeping
    /// what earlier builds left there (all but the current set's file).
    fn build(&self, store: &Store) -> Result<TitleSet> {
        if let Some(dir) = &self.dir {
            let current = self.current();
            let keep = current.as_ref().and_then(|c| c.file.as_ref());
            sweep(dir, keep.map(|f| f.0.as_path()));
        }
        TitleSet::build_in(store, self.dir.as_deref())
    }

    fn set(&self, set: TitleSet) {
        let old = self
            .current
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(Arc::new(set));
        // Dropped outside the lock: the last holder removes its file.
        drop(old);
    }

    /// The least time between background rebuilds ([`MIN_INTERVAL`] by
    /// default; tests shorten it).
    pub fn set_interval(&self, interval: Duration) {
        self.lock().interval = interval;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Follows the store at `path` (the live indexer's): builds now, and
    /// again after commits.
    pub(crate) fn follow(self: &Arc<Self>, path: PathBuf) {
        {
            let mut s = self.lock();
            s.source = Some(path);
            s.dirty = true;
            s.behind = false;
        }
        self.kick();
    }

    /// Stops following: no more rebuilds (the live indexer is stopping).
    /// The set built last keeps serving whoever still holds the index.
    pub(crate) fn unfollow(&self) {
        self.lock().source = None;
    }

    /// Ends background builds for good, for a caller about to remove the
    /// index's folder (X-bench-scratch-race): none starts again, and this
    /// waits up to `timeout` for one under way, which may still be
    /// writing in [`TITLES_DIR`]. Returns whether none is under way. A
    /// builder waiting out its interval is woken and exits at once,
    /// writing nothing more. Once none is under way, the current set is
    /// let go here, so its file goes now (unless a lookup still holds the
    /// set) rather than whenever the last holder of these titles drops them,
    /// which may be the builder's thread. The server doesn't call this:
    /// its builds end with the process, and the next start sweeps what
    /// they left.
    pub fn close(&self, timeout: Duration) -> bool {
        let mut s = self.lock();
        s.closed = true;
        s.source = None;
        self.wake.close();
        let (s, _) = self
            .idle
            .wait_timeout_while(s, timeout, |s| s.building)
            .unwrap_or_else(PoisonError::into_inner);
        let ended = !s.building;
        drop(s);
        if ended {
            let set = self
                .current
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            drop(set);
        }
        ended
    }

    /// A commit happened: rebuild when the interval allows.
    pub(crate) fn committed(self: &Arc<Self>) {
        self.lock().dirty = true;
        self.kick();
    }

    /// Whether the live indexer has a backlog. While it has, no build
    /// starts (each would read the whole store again, mid-drain); once it
    /// has caught up, the commits it made meanwhile get their build.
    pub(crate) fn set_behind(self: &Arc<Self>, behind: bool) {
        let caught_up = {
            let mut s = self.lock();
            let was = std::mem::replace(&mut s.behind, behind);
            was && !behind
        };
        if caught_up {
            self.kick();
        }
    }

    /// Whether builds are waiting for the live indexer (tests).
    #[cfg(test)]
    pub(crate) fn is_behind(&self) -> bool {
        self.lock().behind
    }

    /// Whether a builder thread is running (tests).
    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.lock().running
    }

    /// Tests only: holds a build that's starting while a hold is set.
    #[cfg(test)]
    fn wait_for_release(&self) {
        let hold = self.hold.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(rx) = hold.as_ref() {
            self.held.store(true, Ordering::SeqCst);
            let _ = rx.recv();
        }
    }

    /// Tests only: holds a builder whose build has ended, before it
    /// waits out its interval, while a hold is set.
    #[cfg(test)]
    fn wait_after_build(&self) {
        let hold = self
            .hold_after
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(rx) = hold.as_ref() {
            self.held_after.store(true, Ordering::SeqCst);
            let _ = rx.recv();
        }
    }

    fn kick(self: &Arc<Self>) {
        {
            let mut s = self.lock();
            if s.running || s.closed || s.source.is_none() || !s.dirty || s.behind {
                return;
            }
            s.running = true;
        }
        let weak = Arc::downgrade(self);
        let wake = Arc::clone(&self.wake);
        let spawned = std::thread::Builder::new()
            .name("titles".into())
            .spawn(move || builder(weak, &wake));
        if spawned.is_err() {
            self.lock().running = false;
        }
    }
}

/// The builder's store connection: no memory map. The build reads the
/// store once, front to back, and pages this connection mapped would
/// count in the process's resident memory again on top of the other
/// connections' maps of the same file (X-import-drain-memory).
fn builder_config() -> StoreConfig {
    StoreConfig {
        mmap_size: 0,
        ..StoreConfig::default()
    }
}

/// The builder thread: builds while there are commits it hasn't seen,
/// waiting out the interval after each build, and exits when there are
/// none, the index is gone, or it's closed ([`Titles::close`] ends the
/// wait at once).
fn builder(titles: Weak<Titles>, wake: &Wake) {
    // A panic mid-build mustn't leave the set marked as building forever,
    // so no later commit could start one.
    struct Reset<'a>(&'a Weak<Titles>);
    impl Drop for Reset<'_> {
        fn drop(&mut self) {
            if std::thread::panicking()
                && let Some(t) = self.0.upgrade()
            {
                let mut s = t.lock();
                s.running = false;
                s.building = false;
                drop(s);
                t.idle.notify_all();
            }
        }
    }
    let _reset = Reset(&titles);
    loop {
        let Some(t) = titles.upgrade() else {
            return;
        };
        let (path, interval) = {
            let mut s = t.lock();
            // Behind: the dirty flag stays, for `set_behind` to act on.
            if s.closed || !s.dirty || s.behind {
                s.running = false;
                return;
            }
            let Some(path) = s.source.clone() else {
                s.running = false;
                return;
            };
            s.dirty = false;
            s.building = true;
            (path, s.interval)
        };
        #[cfg(test)]
        t.wait_for_release();
        let started = Instant::now();
        let built = Store::open_reader(&path, builder_config())
            .map_err(Error::from)
            .and_then(|store| t.build(&store));
        match built {
            Ok(set) => {
                lodestar_log::log_event!(
                    crate::log_events::SUGGEST_TITLES_REBUILT,
                    titles = lodestar_log::Count(set.len() as u64)
                );
                t.set(set);
            }
            Err(e) => {
                lodestar_log::log_event!(
                    crate::log_events::SUGGEST_TITLES_FAILED,
                    error = lodestar_log::Error::new(&e)
                );
                // Try again after the interval.
                t.lock().dirty = true;
                #[cfg(test)]
                t.failures.fetch_add(1, Ordering::Relaxed);
            }
        }
        t.lock().building = false;
        t.idle.notify_all();
        // Rebuilds take at most a tenth of the time.
        let pause = interval.max(started.elapsed() * 10);
        #[cfg(test)]
        t.wait_after_build();
        drop(t);
        wake.pause(pause);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- main's in-memory build (before X-import-drain-memory), the oracle ----

    /// One entry per title from its spellings, sorted: the counts added up
    /// and the most used spelling kept (the first in byte order on a tie).
    /// Spellings of a title are adjacent, sharing the folded key.
    fn merge_spellings(spellings: Vec<(Spelling, [u32; 4])>) -> Vec<(Spelling, usize, u64)> {
        let folded_len = |k: &[u8]| k.iter().position(|b| *b == 0).unwrap_or(k.len());
        let mut out: Vec<(Spelling, usize, u64)> = Vec::with_capacity(spellings.len());
        let mut group: Option<(Spelling, u32, [u32; 4])> = None;
        let finish = |g: (Spelling, u32, [u32; 4]), out: &mut Vec<(Spelling, usize, u64)>| {
            let folded = folded_len(&g.0);
            out.push((g.0, folded, pack(g.2)));
        };
        for (key, counts) in spellings {
            let n: u32 = counts.iter().fold(0u32, |a, c| a.saturating_add(*c));
            match &mut group {
                Some((best, best_n, total))
                    if best[..folded_len(best)] == key[..folded_len(&key)] =>
                {
                    for (t, c) in total.iter_mut().zip(counts) {
                        *t = t.saturating_add(c);
                    }
                    if n > *best_n {
                        *best = key;
                        *best_n = n;
                    }
                }
                _ => {
                    if let Some(g) = group.take() {
                        finish(g, &mut out);
                    }
                    group = Some((key, n, counts));
                }
            }
        }
        if let Some(g) = group {
            finish(g, &mut out);
        }
        out
    }

    /// The byte just past the first char of `s` at or after `from`, if any.
    fn next_char(s: &[u8], from: usize) -> Option<usize> {
        let first = *s.get(from)?;
        let len = match first {
            b if b < 0x80 => 1,
            b if b >= 0xF0 => 4,
            b if b >= 0xE0 => 3,
            _ => 2,
        };
        Some((from + len).min(s.len()))
    }

    type Big = (HashMap<Box<str>, [Box<[u32]>; 4]>, Vec<(Box<str>, u64)>);

    /// The precomputed rankings: every folded prefix (whole chars) shared by
    /// more than [`SCAN_CAP`] titles, with its best [`TOP`] per visibility.
    /// `entries` are sorted, `(key, folded length, counts)`.
    fn big_prefixes(entries: &[(Spelling, usize, u64)]) -> Big {
        let mut big = HashMap::new();
        let mut pinned: Vec<(Box<str>, u64)> = Vec::new();
        let mut pin_of: HashMap<usize, u32> = HashMap::new();
        // Ranges of `entries` sharing a prefix of `len` bytes, over the cap.
        let mut todo: Vec<(usize, usize, usize)> = Vec::new();
        if entries.len() > SCAN_CAP {
            todo.push((0, entries.len(), 0));
        }
        while let Some((lo, hi, len)) = todo.pop() {
            let mut j = lo;
            while j < hi {
                let (key, folded, _) = &entries[j];
                let Some(next) = next_char(&key[..*folded], len) else {
                    // Exactly the prefix: no longer prefix to group under.
                    j += 1;
                    continue;
                };
                let p = &key[..next];
                let mut end = j + 1;
                while end < hi && entries[end].0.starts_with(p) && entries[end].1 >= next {
                    end += 1;
                }
                if end - j > SCAN_CAP {
                    let prefix: Box<str> = String::from_utf8_lossy(p).into();
                    let lists = std::array::from_fn(|combo| {
                        let mut best: Vec<usize> = (j..end)
                            .filter(|&e| visible(entries[e].2, combo) > 0)
                            .collect();
                        let rank = |a: &usize, b: &usize| {
                            visible(entries[*b].2, combo)
                                .cmp(&visible(entries[*a].2, combo))
                                .then_with(|| entries[*a].0.cmp(&entries[*b].0))
                        };
                        if best.len() > TOP {
                            best.select_nth_unstable_by(TOP, rank);
                            best.truncate(TOP);
                        }
                        best.sort_unstable_by(rank);
                        best.into_iter()
                            .map(|e| {
                                *pin_of.entry(e).or_insert_with(|| {
                                    let (key, folded, packed) = &entries[e];
                                    let display = String::from_utf8_lossy(&key[folded + 1..]);
                                    pinned.push((display.into(), *packed));
                                    (pinned.len() - 1) as u32
                                })
                            })
                            .collect()
                    });
                    big.insert(prefix, lists);
                    todo.push((j, end, next));
                }
                j = end;
            }
        }
        (big, pinned)
    }

    fn set_of(titles: &[(&str, usize)]) -> TitleSet {
        let mut entries: Vec<(Spelling, usize, u64)> = titles
            .iter()
            .map(|(t, class_)| {
                let key = fold(t, false);
                let folded = key.len();
                let mut k = key.into_bytes();
                k.push(0);
                k.extend_from_slice(t.as_bytes());
                let mut counts = [0; 4];
                counts[*class_] = 1;
                (k.into_boxed_slice(), folded, pack(counts))
            })
            .collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut b = MapBuilder::memory();
        for (k, _, v) in &entries {
            b.insert(k, *v).unwrap();
        }
        let (big, pinned) = big_prefixes(&entries);
        TitleSet {
            fst: open_fst(OwnedBytes::new(b.into_inner().unwrap())).unwrap(),
            big,
            pinned,
            torrents: titles.len() as u64,
            took: Duration::ZERO,
            file: None,
        }
    }

    const PLAIN: Shown = Shown {
        adult: false,
        hidden: false,
    };

    /// A store of torrents named `names`, enriched.
    fn store_of(names: &[&str]) -> Store {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        fill(&mut store, names);
        store
    }

    /// Adds torrents named `names` to `store`, enriched.
    fn fill(store: &mut Store, names: &[&str]) {
        use lodestar_bencode::{OwnedValue, to_vec};
        for name in names {
            let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
            let raw = to_vec(&OwnedValue::Dict(
                [
                    ("length", OwnedValue::Int(1 << 30)),
                    ("name", b(name)),
                    ("piece length", OwnedValue::Int(1 << 16)),
                    ("pieces", OwnedValue::Bytes(vec![0; 20])),
                ]
                .into_iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v))
                .collect(),
            ));
            let info = lodestar_metainfo::Info::parse(&raw).unwrap();
            store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1_700_000_000,
                    metadata_at: 1_700_000_001,
                    extra_flags: 0,
                    source: lodestar_store::SourceId::new(0).unwrap(),
                }])
                .unwrap();
        }
        while lodestar_pipeline::enrich::enrich_stored(store, 0, 100)
            .unwrap()
            .is_some()
        {}
    }

    #[test]
    fn a_build_reads_every_chunk() {
        // Seven torrents, read three at a time here.
        let names = [
            "Alpha.2001.1080p.mkv",
            "Bravo.2002.1080p.mkv",
            "Charlie.2003.1080p.mkv",
            "Delta.2004.1080p.mkv",
            "Echo.2005.1080p.mkv",
            "Foxtrot.2006.1080p.mkv",
            "alpha.2007.720p.mkv",
        ];
        let set = TitleSet::build(&store_of(&names)).unwrap();
        assert_eq!(set.torrents(), 7);
        // `Alpha` and `alpha` are one title, spelt as the first in byte
        // order on a tie.
        assert_eq!(set.len(), 6);
        let alpha = set.lookup("alpha", PLAIN, 5);
        assert_eq!((alpha[0].display.as_str(), alpha[0].count), ("Alpha", 2));
        assert_eq!(set.lookup("foxtrot", PLAIN, 5).len(), 1);
    }

    /// While the core gate is set, a build reads the titles of the
    /// torrents the core re-judge has judged, in id order, and every
    /// title once it finishes.
    #[test]
    fn a_build_leaves_out_what_the_core_gate_holds_back() {
        let mut store = store_of(&["Alpha.2001.1080p.mkv", "Bravo.2002.1080p.mkv"]);
        store.set_core_switch("CS-3a", false).unwrap();
        store.set_core_switch("CS-3a", true).unwrap();
        assert_eq!(TitleSet::build(&store).unwrap().torrents(), 0);
        // The core version the store records as judged, with no pass yet.
        let version = 1;
        let pass = store.core_rejudge_due(version).unwrap().unwrap();
        let second = lodestar_store::CorePass {
            phase: 2,
            after: 1,
            ..pass
        };
        store.set_core_rejudge(version, &second).unwrap();
        let set = TitleSet::build(&store).unwrap();
        assert_eq!(set.torrents(), 1);
        assert_eq!(set.lookup("alpha", PLAIN, 5).len(), 1);
        assert!(set.lookup("bravo", PLAIN, 5).is_empty());
        store.finish_core_rejudge(version).unwrap();
        assert_eq!(TitleSet::build(&store).unwrap().torrents(), 2);
    }

    #[test]
    fn spellings_merge_into_one_title() {
        let sp = |t: &str, c: [u32; 4]| -> (Spelling, [u32; 4]) {
            let mut k = fold(t, false).into_bytes();
            k.push(0);
            k.extend_from_slice(t.as_bytes());
            (k.into_boxed_slice(), c)
        };
        let mut all = vec![
            sp("The Matrix", [1, 0, 0, 0]),
            sp("the matrix", [2, 1, 0, 0]),
            sp("THE MATRIX", [0, 0, 1, 0]),
            sp("Matrix", [1, 0, 0, 0]),
            sp("Ab", [1, 0, 0, 0]),
            sp("ab", [1, 0, 0, 0]),
        ];
        all.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut g = Grouper::default();
        let mut entries: Vec<Entry> = all
            .iter()
            .filter_map(|(k, c)| g.push(k.clone(), *c))
            .collect();
        entries.extend(g.finish());
        assert_eq!(
            entries,
            merge_spellings(all),
            "as main's build grouped them"
        );
        let got: Vec<(String, u64)> = entries
            .into_iter()
            .map(|(k, folded, packed)| {
                (String::from_utf8(k[folded + 1..].to_vec()).unwrap(), packed)
            })
            .collect();
        assert_eq!(
            got,
            [
                // A tie: the first in byte order.
                ("Ab".to_string(), pack([2, 0, 0, 0])),
                ("Matrix".to_string(), pack([1, 0, 0, 0])),
                // The most used spelling, every class added up.
                ("the matrix".to_string(), pack([3, 1, 1, 0])),
            ]
        );
    }

    #[test]
    fn an_unfollowed_set_never_rebuilds() {
        let t = Arc::new(Titles::default());
        t.follow(PathBuf::from("/nonexistent/lodestar-test.db"));
        t.unfollow();
        // A commit after the live indexer stopped starts nothing.
        t.lock().running = false;
        t.committed();
        assert!(!t.lock().running);
        assert!(t.current().is_none());
    }

    #[test]
    fn folding() {
        assert_eq!(fold("  The Dark-Knight  ", false), "the dark knight");
        assert_eq!(fold("Amélie", false), "amelie");
        assert_eq!(fold("ＡＢＣ", false), "abc");
        assert_eq!(fold("dark ", true), "dark ");
        assert_eq!(fold("dark-", true), "dark ");
        assert_eq!(fold(" -", true), "");
        assert_eq!(
            fold("Spider-Man: No Way Home", false),
            "spider man no way home"
        );
        assert_eq!(fold("千と千尋", false), "千と千尋");
    }

    #[test]
    fn packing_and_visibility() {
        let p = pack([1, 2, 3, 70_000]);
        assert_eq!(visible(p, 0), 1);
        assert_eq!(visible(p, 1), 3);
        assert_eq!(visible(p, 2), 4);
        assert_eq!(visible(p, 3), 1 + 2 + 3 + 0xFFFF);
    }

    #[test]
    fn prefix_lookup_ranks_and_hides() {
        let s = set_of(&[
            ("The Dark Knight", 0),
            ("The Dark Tower", 0),
            ("The Darkest Hour", 1),
            ("Darkman", 2),
        ]);
        let got = |p: &str, shown| -> Vec<String> {
            s.lookup(&fold(p, true), shown, 10)
                .into_iter()
                .map(|t| t.display)
                .collect()
        };
        assert_eq!(got("the dar", PLAIN), ["The Dark Knight", "The Dark Tower"]);
        assert_eq!(
            got(
                "the dar",
                Shown {
                    adult: true,
                    hidden: false
                }
            ),
            ["The Dark Knight", "The Dark Tower", "The Darkest Hour"]
        );
        assert!(got("dark", PLAIN).is_empty());
        assert_eq!(
            got(
                "dark",
                Shown {
                    adult: false,
                    hidden: true
                }
            ),
            ["Darkman"]
        );
        // A trailing space wants a word boundary.
        assert_eq!(
            got("the dark ", PLAIN),
            ["The Dark Knight", "The Dark Tower"]
        );
        assert!(got("the darkest ", PLAIN).is_empty());
        assert!(s.lookup("", PLAIN, 10).is_empty());
    }

    #[test]
    fn wide_prefixes_are_precomputed_and_agree_with_a_scan() {
        let n = SCAN_CAP * 3;
        let titles: Vec<(String, usize)> = (0..n)
            .map(|i| (format!("Alpha {i:05}"), usize::from(i % 7 == 0)))
            .chain((0..50).map(|i| (format!("Beta {i}"), 0)))
            .collect();
        let refs: Vec<(&str, usize)> = titles.iter().map(|(t, c)| (t.as_str(), *c)).collect();
        let mut s = set_of(&refs);
        assert!(s.big.contains_key("a"));
        assert!(s.big.contains_key("alpha 0"));
        assert!(!s.big.contains_key("b"));
        // Every count is 1 here, so the best are the first by key.
        let got = s.lookup("alpha", PLAIN, 5);
        let want: Vec<String> = (1..=6)
            .filter(|i| i % 7 != 0)
            .map(|i| format!("Alpha {i:05}"))
            .take(5)
            .collect();
        assert_eq!(
            got.iter().map(|t| t.display.clone()).collect::<Vec<_>>(),
            want
        );
        // Adult entries are listed only when shown.
        let adult = s.lookup(
            "alpha 0000",
            Shown {
                adult: true,
                hidden: false,
            },
            3,
        );
        assert_eq!(adult[0].display, "Alpha 00000");
        assert_ne!(s.lookup("alpha 0000", PLAIN, 3)[0].display, "Alpha 00000");
        assert!(s.memory_bytes() > s.fst.as_fst().size());
        // A narrow prefix scans.
        assert_eq!(s.lookup("beta 4", PLAIN, 20).len(), 11);
        s.big.clear();
        assert_eq!(s.lookup("beta 4", PLAIN, 20).len(), 11);
    }

    // ---- X-import-drain-memory: the bounded build ----

    /// The spelling key of one title occurrence, as the build forms it.
    fn spelling(title: &str) -> Option<Spelling> {
        let key = fold(title, false);
        if key.is_empty() || key.len() > MAX_TITLE_BYTES {
            return None;
        }
        let display = title.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut k = key.into_bytes();
        k.push(0);
        k.extend_from_slice(display.as_bytes());
        Some(k.into_boxed_slice())
    }

    /// The set main's in-memory build makes from these occurrences.
    fn reference(occurrences: &[(String, usize)]) -> TitleSet {
        let mut by_key: HashMap<Spelling, [u32; 4]> = HashMap::new();
        for (t, c) in occurrences {
            if let Some(k) = spelling(t) {
                by_key.entry(k).or_default()[*c] += 1;
            }
        }
        let mut spellings: Vec<_> = by_key.into_iter().collect();
        spellings.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let entries = merge_spellings(spellings);
        let mut b = MapBuilder::memory();
        for (k, _, v) in &entries {
            b.insert(k, *v).unwrap();
        }
        let (big, pinned) = big_prefixes(&entries);
        TitleSet {
            fst: open_fst(OwnedBytes::new(b.into_inner().unwrap())).unwrap(),
            big,
            pinned,
            torrents: 0,
            took: Duration::ZERO,
            file: None,
        }
    }

    /// The same through the bounded build: the occurrences in this order,
    /// spilled into a run every `run` of them.
    fn streamed(occurrences: &[(String, usize)], run: usize, dir: Option<&Path>) -> TitleSet {
        let mut work = Work::new(dir).unwrap();
        let mut runs = Vec::new();
        let mut held: HashMap<Spelling, [u32; 4]> = HashMap::new();
        for (i, (t, c)) in occurrences.iter().enumerate() {
            if let Some(k) = spelling(t) {
                let counts = held.entry(k).or_default();
                counts[*c] = counts[*c].saturating_add(1);
            }
            if (i + 1) % run == 0 {
                runs.push(work.spill(&mut held).unwrap());
            }
        }
        runs.push(work.spill(&mut held).unwrap());
        let (fst, file, (big, pinned)) = assemble(&mut work, runs).unwrap();
        TitleSet {
            fst,
            big,
            pinned,
            torrents: 0,
            took: Duration::ZERO,
            file,
        }
    }

    /// The precomputed rankings as titles, so pinned indexes don't matter.
    fn rankings(s: &TitleSet) -> std::collections::BTreeMap<String, Vec<Vec<(String, u64)>>> {
        s.big
            .iter()
            .map(|(p, lists)| {
                let lists = lists
                    .iter()
                    .map(|l| {
                        l.iter()
                            .map(|&i| {
                                let (d, packed) = &s.pinned[i as usize];
                                (d.to_string(), *packed)
                            })
                            .collect()
                    })
                    .collect();
                (p.to_string(), lists)
            })
            .collect()
    }

    fn entries(s: &TitleSet) -> Vec<(Vec<u8>, u64)> {
        let mut out = Vec::new();
        let mut st = s.fst.stream();
        while let Some((k, v)) = st.next() {
            out.push((k.to_vec(), v));
        }
        out
    }

    fn assert_same(got: &TitleSet, want: &TitleSet, probes: &[String]) {
        assert_eq!(entries(got), entries(want));
        assert_eq!(rankings(got), rankings(want));
        for p in probes {
            for combo in 0..4 {
                let shown = Shown {
                    adult: combo & 1 != 0,
                    hidden: combo & 2 != 0,
                };
                assert_eq!(got.lookup(p, shown, 30), want.lookup(p, shown, 30), "{p:?}");
            }
        }
    }

    fn probes(occurrences: &[(String, usize)]) -> Vec<String> {
        let mut p: Vec<String> = occurrences
            .iter()
            .take(40)
            .flat_map(|(t, _)| {
                let f = fold(t, false);
                let cut: Vec<String> = f
                    .char_indices()
                    .map(|(i, c)| f[..i + c.len_utf8()].to_string())
                    .collect();
                cut
            })
            .collect();
        p.extend(["a", "b", "a ", "ab", "ba", "e"].map(String::from));
        p
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(6))]
        /// The bounded build gives the set the in-memory build gave,
        /// precomputed rankings and ties included, however the
        /// occurrences fall into runs. Few letters and their spellings
        /// (case, an accent, a Cyrillic letter that stays two bytes after
        /// folding) make two wide prefixes, `a` and `ж` (where byte and
        /// char prefixes differ), spellings of one title split across
        /// runs, and mostly unique titles, so the precomputed lists are
        /// cut among ties.
        #[test]
        fn the_bounded_build_matches_the_in_memory_one(
            occurrences in proptest::collection::vec(("[aAжЖ][aAbBéжЖ ]{6,14}", 0usize..4), 10000..13000),
            run in 1usize..5000,
            on_disk in proptest::bool::ANY,
        ) {
            let want = reference(&occurrences);
            proptest::prop_assert!(
                want.big.contains_key("a") && want.big.contains_key("ж"),
                "the case should have both wide prefixes"
            );
            let dir = tempfile::tempdir().unwrap();
            let got = streamed(&occurrences, run, on_disk.then_some(dir.path()));
            assert_same(&got, &want, &probes(&occurrences));
            proptest::prop_assert_eq!(got.file.is_some(), on_disk);
        }
    }

    #[test]
    fn the_bounded_build_matches_on_edge_cases() {
        let dir = tempfile::tempdir().unwrap();
        let cases: Vec<Vec<(String, usize)>> = vec![
            // Nothing at all.
            vec![],
            // One title, one spelling.
            vec![("Alpha".into(), 0)],
            // Two spellings tied, in different runs: the first in byte order.
            vec![("alpha".into(), 0), ("Alpha".into(), 1)],
            // A title that is a prefix of the next, and non-ASCII.
            vec![
                ("ab".into(), 0),
                ("abc".into(), 2),
                ("千と".into(), 0),
                ("千と千尋".into(), 3),
            ],
            // A wide prefix of equal counts, out of order: every list is
            // cut among ties, which go to the first in key order.
            (0..SCAN_CAP + 300)
                .rev()
                .map(|i| (format!("Alpha {:05}", (i * 7919) % (SCAN_CAP + 300)), i % 4))
                .collect(),
        ];
        for occ in &cases {
            let want = reference(occ);
            for run in [1, 2, 100] {
                for d in [None, Some(dir.path())] {
                    assert_same(&streamed(occ, run, d), &want, &probes(occ));
                }
            }
        }
    }

    /// Through the store, with real spills: a run every few spellings
    /// against one run in memory.
    #[test]
    fn a_build_from_the_store_spills_and_merges_runs() {
        let names: Vec<String> = (0..40)
            .map(|i| {
                format!(
                    "{}.Title.{}.1080p.mkv",
                    ["Alpha", "Bravo", "alpha"][i % 3],
                    2000 + i
                )
            })
            .collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let store = store_of(&refs);
        let dir = tempfile::tempdir().unwrap();
        let spilled = TitleSet::build_with_runs(&store, Some(dir.path()), 64).unwrap();
        let one = TitleSet::build_with_runs(&store, None, usize::MAX).unwrap();
        assert_same(&spilled, &one, &["alpha".into(), "bravo t".into()]);
        assert_eq!(spilled.torrents(), 40);
    }

    #[test]
    fn a_build_in_a_folder_maps_its_file_and_removes_its_runs() {
        let names = [
            "Alpha.2001.1080p.mkv",
            "Bravo.2002.1080p.mkv",
            "alpha.2007.720p.mkv",
        ];
        let store = store_of(&names);
        let dir = tempfile::tempdir().unwrap();
        let set = TitleSet::build_in(&store, Some(dir.path())).unwrap();
        let mem = TitleSet::build(&store).unwrap();
        assert_same(&set, &mem, &["alpha".into(), "b".into()]);
        let file = set.file.as_ref().unwrap().0.clone();
        let listed: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(
            listed,
            std::slice::from_ref(&file),
            "only the set's file stays"
        );
        // The FST is mapped, not held.
        assert_eq!(
            set.memory_bytes(),
            mem.memory_bytes() - mem.fst.as_fst().size()
        );
        drop(set);
        assert!(!file.exists(), "a dropped set removes its file");
    }

    #[test]
    fn a_bad_set_file_is_refused() {
        let store = store_of(&["Alpha.2001.1080p.mkv", "Bravo.2002.1080p.mkv"]);
        let dir = tempfile::tempdir().unwrap();
        let set = TitleSet::build_in(&store, Some(dir.path())).unwrap();
        let good = std::fs::read(&set.file.as_ref().unwrap().0).unwrap();
        assert!(
            open_set(&dir.path().join("missing.fst")).is_err(),
            "missing"
        );
        let mut cases: Vec<(&str, Vec<u8>)> = vec![
            ("short", good[..10].to_vec()),
            ("header only", good[..HEADER].to_vec()),
            ("truncated", good[..good.len() - 1].to_vec()),
        ];
        let mut patched = |what, at: usize, bytes: &[u8]| {
            let mut b = good.clone();
            b[at..at + bytes.len()].copy_from_slice(bytes);
            cases.push((what, b));
        };
        patched("magic", 0, b"X");
        patched("version", 8, &2u32.to_le_bytes());
        patched("count", 16, &99u64.to_le_bytes());
        patched("checksum", 12, &[0; 4]);
        patched("fst", HEADER, &[0xFF; 8]);
        // One flipped byte in the middle of the FST: only the checksum
        // can tell.
        let mid = HEADER + (good.len() - HEADER) / 2;
        patched("a byte mid-FST", mid, &[good[mid] ^ 0x01]);
        // Each case in its own file, never one rewritten in place.
        for (i, (what, bytes)) in cases.into_iter().enumerate() {
            let path = dir.path().join(format!("bad-{i}.fst"));
            std::fs::write(&path, bytes).unwrap();
            assert!(open_set(&path).is_err(), "{what}");
        }
        let path = dir.path().join("good.fst");
        std::fs::write(&path, &good).unwrap();
        assert_eq!(open_set(&path).unwrap().len(), 2);
    }

    #[test]
    fn a_failed_build_keeps_the_last_set_and_leaves_nothing() {
        let mut store = store_of(&["Alpha.2001.1080p.mkv"]);
        let dir = tempfile::tempdir().unwrap();
        let titles = Titles::at(dir.path().to_path_buf());
        titles.rebuild_from(&store).unwrap();
        let first = titles.current().unwrap();
        fill(&mut store, &["Bravo.2002.1080p.mkv"]);
        // A store the build can't read: it fails after starting its runs.
        store
            .connection()
            .execute_batch("ALTER TABLE torrent_parsed RENAME TO gone")
            .unwrap();
        assert!(titles.rebuild_from(&store).is_err());
        let still = titles.current().unwrap();
        assert!(
            Arc::ptr_eq(&first, &still),
            "the last good set still serves"
        );
        assert_eq!(still.lookup("alpha", PLAIN, 5).len(), 1);
        let listed: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(listed, [first.file.as_ref().unwrap().0.clone()]);
    }

    #[test]
    fn a_build_sweeps_what_crashed_builds_left() {
        let store = store_of(&["Alpha.2001.1080p.mkv"]);
        let dir = tempfile::tempdir().unwrap();
        let titles = Titles::at(dir.path().to_path_buf());
        titles.rebuild_from(&store).unwrap();
        let first = titles.current().unwrap();
        // A crashed build's runs and set, and a file that isn't ours.
        let runs = dir.path().join(format!("{BUILD_PREFIX}dead"));
        std::fs::create_dir(&runs).unwrap();
        std::fs::write(runs.join("run-0"), b"x").unwrap();
        let stale = dir.path().join(format!("{SET_PREFIX}dead{SET_SUFFIX}"));
        std::fs::write(&stale, b"x").unwrap();
        let other = dir.path().join("notes.txt");
        std::fs::write(&other, b"x").unwrap();
        titles.rebuild_from(&store).unwrap();
        let second = titles.current().unwrap();
        assert!(!runs.exists() && !stale.exists() && other.exists());
        // The set still held keeps its file until it's dropped.
        let first_file = first.file.as_ref().unwrap().0.clone();
        assert!(first_file.exists());
        drop(first);
        assert!(!first_file.exists());
        assert!(second.file.as_ref().unwrap().0.exists());
        assert_eq!(second.lookup("alpha", PLAIN, 5).len(), 1);
    }

    /// A deleted torrent's title leaves the disk with the next build: no
    /// set file under `titles/` holds it once the old set is dropped.
    #[test]
    fn a_deleted_title_leaves_every_set_file() {
        let mut store = store_of(&["Purgeme.Unique.2001.1080p.mkv", "Keeper.2002.1080p.mkv"]);
        let dir = tempfile::tempdir().unwrap();
        let titles = Titles::at(dir.path().to_path_buf());
        titles.rebuild_from(&store).unwrap();
        // Every set file on disk, read as a set: does any key hold `title`?
        let on_disk = |title: &str| {
            std::fs::read_dir(dir.path()).unwrap().any(|e| {
                let path = e.unwrap().path();
                let set = open_set(&path).expect("only set files");
                let mut keys = set.stream();
                let mut found = false;
                while let Some((k, _)) = keys.next() {
                    found |= k.starts_with(title.as_bytes());
                }
                found
            })
        };
        let listing = || -> Vec<String> {
            std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        };
        assert!(on_disk("purgeme unique"), "the probe finds a title");
        // A search still holding the old set across the rebuild.
        let held = titles.current().unwrap();
        let hash = store.torrent(1).unwrap().unwrap().info_hash.0;
        store.delete_torrents(&[hash]).unwrap();
        titles.rebuild_from(&store).unwrap();
        assert_eq!(
            listing().len(),
            2,
            "the held set keeps its file: {:?}",
            listing()
        );
        drop(held);
        assert!(!on_disk("purgeme unique"), "no set file holds it");
        assert!(on_disk("keeper"));
        assert_eq!(listing().len(), 1, "{:?}", listing());
        // A later start sweeps what this run left.
        drop(titles);
        std::fs::write(
            dir.path().join(format!("{SET_PREFIX}crashed{SET_SUFFIX}")),
            b"x",
        )
        .unwrap();
        let _again = Titles::at(dir.path().to_path_buf());
        assert!(listing().is_empty(), "{:?}", listing());
    }

    /// A write that fails partway through the set file (a full disk)
    /// leaves the folder holding only the old set, which still serves.
    #[test]
    fn a_failed_write_keeps_the_old_set_and_leaves_nothing() {
        let names: Vec<String> = (0..20).map(|i| format!("Title.{i}.2001.mkv")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let store = store_of(&refs);
        let dir = tempfile::tempdir().unwrap();
        let titles = Titles::at(dir.path().to_path_buf());
        titles.rebuild_from(&store).unwrap();
        let old = titles.current().unwrap();
        FAIL_AFTER.with(|f| f.set(Some(5)));
        let failed = titles.rebuild_from(&store);
        FAIL_AFTER.with(|f| f.set(None));
        assert!(failed.is_err());
        assert!(Arc::ptr_eq(&titles.current().unwrap(), &old));
        assert_eq!(old.lookup("title 1", PLAIN, 30).len(), 11);
        let listed: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(listed, [old.file.as_ref().unwrap().0.clone()]);
    }

    /// A background build that fails keeps the set dirty: the builder
    /// tries again, and once the store reads again the set is built.
    #[test]
    fn a_failed_background_build_stays_dirty() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        fill(&mut store, &["Alpha.2001.1080p.mkv"]);
        let t = Arc::new(Titles::at(dir.path().join(TITLES_DIR)));
        t.set_interval(Duration::from_millis(1));
        let has = |p: &str| {
            t.current()
                .is_some_and(|s| !s.lookup(p, PLAIN, 1).is_empty())
        };
        t.follow(db.clone());
        wait_for("the first build", || has("alpha"));
        wait_for("the builder to stop", || !t.is_running());
        let rename = |from: &str, to: &str| {
            store
                .connection()
                .execute_batch(&format!("ALTER TABLE {from} RENAME TO {to}"))
                .unwrap();
        };
        rename("torrent_parsed", "parked");
        t.committed();
        wait_for("a failed build", || t.failures.load(Ordering::Relaxed) > 0);
        // Hold the next attempt, to look at the flag the failure left.
        t.set_behind(true);
        wait_for("the builder to stop", || !t.is_running());
        assert!(t.lock().dirty, "a failed build stays dirty");
        rename("parked", "torrent_parsed");
        fill(&mut store, &["Bravo.2002.1080p.mkv"]);
        t.set_behind(false);
        wait_for("the build after the store reads again", || has("bravo"));
        t.unfollow();
    }

    #[test]
    fn a_cut_run_is_an_error() {
        let mut work = Work::new(None).unwrap();
        let mut held: HashMap<Spelling, [u32; 4]> = HashMap::new();
        held.insert(spelling("Alpha").unwrap(), [1, 0, 0, 0]);
        let Run::Mem(bytes) = work.spill(&mut held).unwrap() else {
            unreachable!("no folder, so in memory");
        };
        let read = |b: &[u8]| {
            let mut r = RunReader::open(Run::Mem(b.to_vec())).unwrap();
            r.next().and_then(|first| Ok((first, r.next()?)))
        };
        let (first, end) = read(&bytes).unwrap();
        assert!(
            first.is_some() && end.is_none(),
            "a whole run reads to its end"
        );
        assert!(read(&bytes[..2]).is_err(), "cut mid-length");
        assert!(read(&bytes[..6]).is_err(), "cut mid-key");
        assert!(read(&bytes[..bytes.len() - 3]).is_err(), "cut mid-counts");
        let mut long = (MAX_SPELLING as u32 + 1).to_le_bytes().to_vec();
        long.extend_from_slice(&[0; 32]);
        assert!(read(&long).is_err(), "a stated length past the cap");
    }

    #[test]
    fn the_builder_reads_the_store_unmapped() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        drop(Store::open(&db, StoreConfig::default()).unwrap());
        let store = Store::open_reader(&db, builder_config()).unwrap();
        let mmap: i64 = store
            .connection()
            .pragma_query_value(None, "mmap_size", |r| r.get(0))
            .unwrap();
        assert_eq!(mmap, 0);
    }

    /// A prefix is precomputed only past [`SCAN_CAP`] titles: at 4,096
    /// it's scanned, at 4,097 it's ranked in advance, the same as main's.
    #[test]
    fn the_scan_cap_boundary_matches() {
        for n in [SCAN_CAP, SCAN_CAP + 1] {
            let occ: Vec<(String, usize)> = (0..n).map(|i| (format!("Qx {i:05}"), i % 4)).collect();
            let want = reference(&occ);
            let got = streamed(&occ, 1000, None);
            assert_eq!(got.big.contains_key("q"), n > SCAN_CAP);
            assert_same(&got, &want, &probes(&occ));
        }
    }

    /// Waits for `ok`, failing after 10 s with `what`.
    fn wait_for(what: &str, ok: impl Fn() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(start.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// X-bench-scratch-race: `close` waits for the build under way, which
    /// may be writing in the titles folder, and no build starts after it.
    #[test]
    fn close_waits_for_the_build_under_way_and_starts_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        fill(&mut store, &["Alpha.2001.1080p.mkv"]);
        let t = Arc::new(Titles::at(dir.path().join(TITLES_DIR)));
        t.set_interval(Duration::from_millis(1));
        let (release, rx) = std::sync::mpsc::channel();
        *t.hold.lock().unwrap() = Some(rx);
        t.follow(db);
        wait_for("a build to start", || t.held.load(Ordering::SeqCst));
        // Held mid-build: `close` gives up at its timeout and says so.
        assert!(!t.close(Duration::from_millis(50)), "a build is under way");
        // Released, the build finishes and `close` sees it end.
        let closing = {
            let t = Arc::clone(&t);
            std::thread::spawn(move || t.close(Duration::from_secs(10)))
        };
        release.send(()).unwrap();
        assert!(
            closing.join().unwrap(),
            "the build ended within the timeout"
        );
        assert!(!t.lock().building);
        wait_for("the builder to stop", || !t.is_running());
        // Closed: a commit, or following again, starts nothing.
        *t.hold.lock().unwrap() = None;
        fill(&mut store, &["Bravo.2002.1080p.mkv"]);
        t.committed();
        t.follow(dir.path().join("s.db"));
        assert!(!t.is_running(), "no builder starts once closed");
        assert!(t.current().is_none(), "close let the set go");
        assert!(
            std::fs::read_dir(dir.path().join(TITLES_DIR))
                .unwrap()
                .next()
                .is_none(),
            "its file went with it, and nothing rebuilt it"
        );
        // Nothing is building, so `close` returns at once.
        assert!(t.close(Duration::ZERO));
    }

    /// X-flake-suggest-close: a builder waiting out its interval after a
    /// build exits as soon as the titles are closed, however long the
    /// interval.
    #[test]
    fn close_ends_a_builders_wait_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        fill(&mut store, &["Alpha.2001.1080p.mkv"]);
        let t = Arc::new(Titles::at(dir.path().join(TITLES_DIR)));
        t.set_interval(Duration::from_secs(3600));
        t.follow(db);
        wait_for("the first build", || t.current().is_some());
        wait_for("the build to end", || !t.lock().building);
        assert!(t.is_running(), "the builder waits out its hour");
        assert!(t.close(Duration::from_secs(10)));
        wait_for("the builder to stop", || !t.is_running());
    }

    /// X-flake-suggest-close: a close that lands after a build ends but
    /// before the builder starts its wait still ends that wait at once.
    #[test]
    fn a_close_before_the_wait_begins_is_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        fill(&mut store, &["Alpha.2001.1080p.mkv"]);
        let t = Arc::new(Titles::at(dir.path().join(TITLES_DIR)));
        t.set_interval(Duration::from_secs(3600));
        let (release, rx) = std::sync::mpsc::channel();
        *t.hold_after.lock().unwrap() = Some(rx);
        t.follow(db);
        wait_for(
            "the build to end and the builder to stop short of its wait",
            || t.held_after.load(Ordering::SeqCst),
        );
        assert!(t.close(Duration::from_secs(10)), "no build is under way");
        release.send(()).unwrap();
        wait_for("the builder to stop", || !t.is_running());
    }

    /// `Wake::pause` waits its full time through spurious wake-ups, and
    /// no longer once closed, whether closed before or during the wait.
    #[test]
    fn a_pause_waits_out_wake_ups_until_closed() {
        let pause = Duration::from_millis(200);
        let w = Arc::new(Wake::default());
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let noise = {
            let (w, stop) = (Arc::clone(&w), Arc::clone(&stop));
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    w.cv.notify_all();
                    std::thread::yield_now();
                }
            })
        };
        let start = Instant::now();
        w.pause(pause);
        assert!(
            start.elapsed() >= pause,
            "woken early: {:?}",
            start.elapsed()
        );
        stop.store(true, Ordering::SeqCst);
        noise.join().unwrap();
        // An hour's pause on its own thread: a pause that doesn't end at
        // the close fails here within 10 s rather than hanging the test.
        let pause_an_hour = |w: &Arc<Wake>| {
            let (done, ended) = std::sync::mpsc::channel();
            let w = Arc::clone(w);
            std::thread::spawn(move || {
                w.pause(Duration::from_secs(3600));
                let _ = done.send(());
            });
            ended
        };
        // Closed during the wait: it ends well before the hour.
        let ended = pause_an_hour(&w);
        w.close();
        assert!(
            ended.recv_timeout(Duration::from_secs(10)).is_ok(),
            "the close ended the wait"
        );
        // Closed before: it returns at once.
        let ended = pause_an_hour(&w);
        assert!(
            ended.recv_timeout(Duration::from_secs(10)).is_ok(),
            "a closed pause doesn't wait"
        );
    }

    /// Dropping the titles ends a builder's wait too: it exits now, not
    /// when its interval would have run out.
    #[test]
    fn dropping_the_titles_ends_a_builders_wait() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        fill(&mut store, &["Alpha.2001.1080p.mkv"]);
        let t = Arc::new(Titles::at(dir.path().join(TITLES_DIR)));
        t.set_interval(Duration::from_secs(3600));
        t.follow(db);
        wait_for("the first build", || t.current().is_some());
        wait_for("the build to end", || !t.lock().building);
        assert!(t.is_running(), "the builder waits out its hour");
        // The builder holds the only other handle on the wake.
        let wake = Arc::clone(&t.wake);
        drop(t);
        wait_for("the builder to exit", || Arc::strong_count(&wake) == 1);
    }

    #[test]
    fn builds_wait_while_the_indexer_is_behind_and_keep_the_dirty_flag() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        fill(&mut store, &["Alpha.2001.1080p.mkv"]);
        let t = Arc::new(Titles::at(dir.path().join(TITLES_DIR)));
        t.set_interval(Duration::from_millis(1));
        let has = |p: &str| {
            t.current()
                .is_some_and(|s| !s.lookup(p, PLAIN, 1).is_empty())
        };
        t.follow(db.clone());
        wait_for("the first build", || has("alpha"));
        wait_for("the builder to stop", || !t.is_running());
        // A drain: commits arrive while the indexer is behind, and none
        // of them starts a builder.
        t.set_behind(true);
        fill(&mut store, &["Bravo.2002.1080p.mkv"]);
        t.committed();
        assert!(!t.is_running(), "no builder starts while behind");
        assert!(t.lock().dirty, "the commit isn't lost");
        assert!(!has("bravo"), "no build while behind");
        // Caught up: the build the commits wanted runs.
        t.set_behind(false);
        wait_for("the build after catching up", || has("bravo"));
        // A restart mid-drain: following again builds at once.
        fill(&mut store, &["Charlie.2003.1080p.mkv"]);
        t.set_behind(true);
        t.committed();
        wait_for("the builder to stop", || !t.lock().running);
        t.follow(db);
        wait_for("the build at the next start", || has("charlie"));
        t.unfollow();
    }
}
