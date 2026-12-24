//! Re-verification of remote workers' results (WK-13b; architecture §19.4
//! "trust but verify"; `docs/decisions/2026-11-30-WK-13b.md`).
//!
//! A remote worker's record is stored on its word: every privacy gate
//! treats the row as private until this node has checked it
//! (`flags::REMOTE_UNVERIFIED`, WK-9). About one result in
//! [`ONE_IN`] is checked here, and every result whose leased key isn't
//! the hash it's stored under (a hybrid found by its v2 key):
//!
//! - **Sample.** [`Sampler`] picks a result by a keyed hash of its key. The
//!   key is new at every start, from the system's random source, and never
//!   leaves the process (no setting, export, log, event or metric holds
//!   it), so a worker can't tell which of its other results are checked.
//! - **Offer.** The remote intake offers each picked result ([`Offers`]).
//!   Each worker has its own queue of at most [`PER_WORKER`] picks, and
//!   all of them together at most [`QUEUE`]. Past either, the picks that
//!   stay are the first in an order only this process knows
//!   ([`Sampler::order`]); the others are dropped and
//!   counted, for their worker too. A result the worker marked
//!   private (BEP 27), or that only private sources reported by the
//!   coordinator's own record, is never checked: its key must never reach
//!   a public peer finder (§18.7). It's counted, and the intake also
//!   counts each worker's private claims in Insights.
//! - **Turns.** [`Reverifier`] runs up to [`CHECKS`] checks at once, at
//!   most [`CHECKS_EACH`] per worker, taking the workers in turn, each pick
//!   once its [`SETTLE`] time has passed. At most [`DIALING`] of them
//!   connect to peers at once, on the fetch pool's own connections.
//! - **Not now.** A check this server can't make (the crawl is paused or
//!   its VPN down, no connection or room in time, no finder that answers,
//!   a store error) says nothing of the worker: it's put back, tried again
//!   later within the same bounds, and counted ([`ReverifyStats::put_off`]).
//!   After [`TRIES`] it's dropped, and counted as such.
//! - **Once.** Each picked (worker, key, lease) is decided once and
//!   remembered while its lease can live ([`REMEMBER`]): a copy is counted,
//!   never queued again.
//! - **Check.** It reads the row stored under the result's primary hash
//!   and checks that it's unverified, that worker's and not private
//!   ([`RemoteRow::Pending`]), and that the content-safety floor refuses
//!   none of its hashes ([`Floor`]; a refused key is never fetched
//!   and counts as unverifiable). It fetches the info dict with the
//!   coordinator's own fetcher ([`Refetch`], peers from its own peer
//!   finders, the fetch options' size cap and timeouts) by the key the
//!   worker was leased, a key a public source reported. The dict must
//!   hash to every one of the row's stored hashes, and the facts
//!   the coordinator would store from it must equal the row's
//!   ([`Store::settle_remote`]).
//! - **Verdict.** They're equal: the bit is cleared on that one row, in the
//!   transaction that compared it, the only path that clears it. A byte or
//!   a number differs ([`differs`]): that worker is quarantined
//!   ([`Verdicts::failed`]); nothing else changes. Anything else (another
//!   reading of the same bytes, no peers, a refused or oversize fetch, the
//!   coordinator's own failure to prepare the dict) is unverifiable:
//!   counted, the row as it is, never a verdict.
//! - **Flag.** A worker whose checks are mostly unverifiable, at least
//!   [`FLAG_AFTER`] of them and [`FLAG_PERCENT`] % or more, is flagged
//!   once per run ([`Verdicts::flagged`]), and so is one whose picks are
//!   mostly dropped. Once a day the share of each worker's results really
//!   checked is told ([`Verdicts::told`]).
//! - **Stop.** When the cluster server or the pipeline closes, the intake
//!   stops the checks ([`Offers::stop`]): a wait or fetch under way ends,
//!   and the queued picks are dropped.
//!
//! The coordinator's lookup of a sampled key is the one public lookup of a
//! `REMOTE_UNVERIFIED` key: a key a public source reported, which the
//! worker didn't mark private, is no secret (decisions file).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use lodestar_bencode::{DecodeOptions, Dict};
use lodestar_classify::FileInfo;
use lodestar_cluster::{Token, WorkerId};
use lodestar_metainfo::{Info, InfoHash, ParseOptions, TextEncoding};
use lodestar_sources::{BoxFuture, Fetcher, Outside, PeerRequest, PoolHandle};

use crate::parse::{Parses, Refused, STORED_LIMITS};
use lodestar_store::workers::{RemoteRow, Settled, StoredFacts, StoredHashes};
use lodestar_store::{Prepared, Preparer, Store, flags};
use siphasher::sip::SipHasher13;
use siphasher::sip128::{Hasher128, SipHasher13 as SipHasher13x128};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};

/// One result in this many is checked: 0.5% (§19.4).
pub const ONE_IN: u64 = 200;

/// Picked results waiting for their check, at most, from all workers
/// together.
pub const QUEUE: usize = 4096;

/// Picked results waiting for their check, at most, from one worker.
pub const PER_WORKER: usize = 256;

/// Checks under way at once, at most, and of one worker's.
pub const CHECKS: usize = 16;
pub const CHECKS_EACH: usize = 4;

/// Of those, the ones that may be connecting to peers, waiting for a
/// connection, or holding a fetched dict, at once; the rest look peers up or
/// wait for their turn.
pub const DIALING: usize = 4;

/// Peers one check tries at once.
pub const PEERS_AT_ONCE: usize = 4;

/// How long a check waits for one of the pool's connections.
pub const DIAL_WAIT: Duration = Duration::from_secs(30);

/// How long after a check that this server couldn't make it's tried again;
/// doubled each time, up to [`RETRY_MOST`].
pub const RETRY: Duration = Duration::from_secs(60);
pub const RETRY_MOST: Duration = Duration::from_secs(3600);

/// How often a check may be put off, at most: the last try is about 3 hours
/// after the first. Then it's dropped, and counted as such.
pub const TRIES: u32 = 8;

/// How often a check may be put off because its row isn't stored: the
/// writer may be behind, or a filter left it out.
pub const TRIES_UNSTORED: u32 = 3;

/// How often each worker's share of results really checked is told.
pub const TOLD_EVERY: Duration = Duration::from_secs(24 * 3600);

/// A worker is flagged once at least this many of its checks are done
/// and [`FLAG_PERCENT`] % or more of them were unverifiable.
pub const FLAG_AFTER: u64 = 16;

/// See [`FLAG_AFTER`]. The same two say when a worker's picks are mostly
/// dropped.
pub const FLAG_PERCENT: u64 = 75;

/// How long after its offer a result is checked: the writer commits well
/// within it, so the row it wrote is there to check.
pub const SETTLE: Duration = Duration::from_secs(60);

/// How long a decided pick is remembered after its last copy: the lease
/// TTL (§19.3), past which that lease has ended.
pub const REMEMBER: Duration = Duration::from_secs(600);

/// Decided picks remembered for one worker, at most.
pub const REMEMBER_MOST: usize = 1024;

/// How long the peer finders get to answer a check's lookup.
pub const LOOKUP_WAIT: Duration = Duration::from_secs(60);

/// Peers a check tries, [`PEERS_AT_ONCE`] at a time, each under the fetch
/// options' own timeouts and size cap.
pub const PEERS: usize = 8;

/// Peers a check asks the pool for, at most, those another install may
/// dial included.
const ASKED: usize = 64;

/// Picks the results to check by a keyed hash of their key.
pub struct Sampler {
    key: [u8; 16],
    one_in: u64,
}

impl std::fmt::Debug for Sampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sampler")
            .field("one_in", &self.one_in)
            .finish_non_exhaustive()
    }
}

impl Sampler {
    /// A sampler that picks about one key in `one_in` ([`ONE_IN`] in
    /// production), under `key`: 128 bits from the system's random
    /// source, new at every start and kept nowhere else.
    pub fn new(key: [u8; 16], one_in: u64) -> Sampler {
        Sampler {
            key,
            one_in: one_in.max(1),
        }
    }

    /// Whether `key` is checked. The same key always gets the same answer
    /// under one sampler.
    pub fn picks(&self, key: &InfoHash) -> bool {
        use std::hash::Hasher;
        let mut h = SipHasher13::new_with_key(&self.key);
        h.write(&key.0);
        h.finish().is_multiple_of(self.one_in)
    }

    /// `key`'s place among the picks when not all of them can be kept: a
    /// keyed hash apart from [`picks`](Self::picks)'s, the same each time.
    fn order(&self, key: &InfoHash) -> u64 {
        use std::hash::Hasher;
        let mut h = SipHasher13::new_with_key(&self.key);
        h.write(b"order");
        h.write(&key.0);
        h.finish()
    }

    /// A keyed digest of everything a record says of its info dict that is
    /// stored or judged.
    fn said(&self, p: &Prepared, files: &[FileInfo]) -> [u8; 16] {
        use std::hash::Hasher;
        let mut h = SipHasher13x128::new_with_key(&self.key);
        let mut bytes = |b: &[u8]| {
            h.write_u64(b.len() as u64);
            h.write(b);
        };
        bytes(p.name.as_bytes());
        let (raw, enc) = (p.name_raw.as_ref()).map_or((&[][..], None), |(r, e)| (r, Some(*e)));
        bytes(raw);
        bytes(&p.info_hash.0);
        bytes(p.info_hash_v2.as_ref().map_or(&[][..], |v| &v.0));
        for id in [enc, p.legacy_enc] {
            h.write_u16(id.map_or(u16::MAX, u16::from));
        }
        for n in [
            p.size,
            p.piece_len,
            p.piece_count,
            p.file_count,
            p.info_size,
        ] {
            h.write_u64(n);
        }
        h.write_i64(p.flags & flags::FROM_DICT);
        h.write_u64(files.len() as u64);
        for f in files {
            h.write_u64(f.path.len() as u64);
            for seg in &f.path {
                h.write_u64(seg.len() as u64);
                h.write(seg.as_bytes());
            }
            h.write_u64(f.size);
            h.write_u8(u8::from(f.padding));
        }
        h.finish128().as_bytes()
    }
}

/// How a row differs from what this server read of the dict `raw` itself, in
/// the order an admin would look: privacy first. `Some` is a difference no
/// reading of that dict gives: its bytes and numbers. `None`, for rows that
/// do differ, is one that two app versions could give, so it never
/// quarantines: the same bytes decoded another way, or marked by another
/// rule (padding, links, warnings), or a hash only one of them kept.
pub fn differs(row: &StoredFacts, own: &StoredFacts, raw: &[u8]) -> Option<Mismatch> {
    let flag = |f: i64| (row.flags ^ own.flags) & f != 0;
    // Both kept a value and they differ.
    fn both<T: PartialEq>(a: &Option<T>, b: &Option<T>) -> bool {
        matches!((a, b), (Some(a), Some(b)) if a != b)
    }
    let pairs = || row.files.files.iter().zip(&own.files.files);
    let files = pairs().any(|(a, b)| {
        a.size != b.size
            || both(&a.pieces_root, &b.pieces_root)
            || both(&a.hashes.md5, &b.hashes.md5)
            || both(&a.hashes.sha1, &b.hashes.sha1)
            || both(&a.hashes.ed2k, &b.hashes.ed2k)
    });
    // The size and the file count leave padding out, so they may differ
    // where the padding marks do, and then each must be its own list's.
    let marked = pairs().any(|(a, b)| a.is_padding() != b.is_padding());
    let sums = |f: &StoredFacts| {
        let real = f.files.files.iter().filter(|f| !f.is_padding());
        real.fold((0u64, 0u64), |(size, n), f| {
            (size.saturating_add(f.size), n + 1)
        })
    };
    let names = (row.name != own.name || row.name_raw != own.name_raw)
        || (row.files.encoding != own.files.encoding || pairs().any(|(a, b)| a.path != b.path));
    let read = match names || marked {
        true => readings(row, own, raw),
        false => Read::ALL,
    };
    let sizes = (row.size, row.file_count) != (own.size, own.file_count)
        && !(marked && read.marks && (row.size, row.file_count) == sums(row));
    if flag(flags::PRIVATE) {
        Some(Mismatch::Private)
    } else if !read.name {
        Some(Mismatch::Name)
    } else if sizes {
        Some(Mismatch::Size)
    } else if row.files.files.len() != own.files.files.len() || files || !read.paths || !read.marks
    {
        Some(Mismatch::Files)
    } else if (row.piece_len, row.piece_count, row.info_size, row.hashes)
        != (own.piece_len, own.piece_count, own.info_size, own.hashes)
    {
        Some(Mismatch::Pieces)
    } else if flag(flags::SINGLE_FILE | flags::V2 | flags::HYBRID) {
        Some(Mismatch::Flags)
    } else {
        None
    }
}

/// Whether what a row says is a reading of the dict's bytes ([`readings`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Read {
    name: bool,
    paths: bool,
    /// The files it marks as padding and `own` doesn't, or the reverse.
    marks: bool,
}

impl Read {
    const ALL: Read = Read {
        name: true,
        paths: true,
        marks: true,
    };
}

/// A dict's files as it lists them, in the order metainfo gives them.
enum Listed<'v, 'a> {
    /// v1 and hybrid: the `files` list.
    List(&'v lodestar_bencode::List<'a>),
    /// Pure v2: the `file tree`, flattened.
    Tree(Vec<(Vec<&'a [u8]>, &'v Dict<'a>)>),
    /// One file, named as the torrent is.
    Single(Vec<&'a [u8]>, Option<&'v Dict<'a>>),
}

impl<'v, 'a> Listed<'v, 'a> {
    fn of(dict: Option<&'v Dict<'a>>, names: &[&'a [u8]]) -> Listed<'v, 'a> {
        let field = |k: &[u8]| dict.and_then(|d| d.get(k));
        if let Some(list) = field(b"files").and_then(|v| v.as_list()) {
            return Listed::List(list);
        }
        if field(b"length").is_none()
            && let Some(tree) = field(b"file tree").and_then(|v| v.as_dict())
        {
            let mut out = Vec::new();
            walk(tree, &mut Vec::new(), &mut out);
            return Listed::Tree(out);
        }
        Listed::Single(names.to_vec(), dict)
    }

    /// The forms of file `i`'s path, and its own dictionary.
    fn file(&self, i: usize) -> ([Vec<&'a [u8]>; 2], Option<&'v Dict<'a>>) {
        match self {
            Listed::List(list) => {
                let file = list.get(i).and_then(|f| f.as_dict());
                let forms = [&b"path"[..], b"path.utf-8"].map(|k| {
                    let segs = file.and_then(|f| f.get(k)).and_then(|p| p.as_list());
                    (segs.into_iter().flat_map(|s| s.iter()))
                        .filter_map(|s| s.as_bytes())
                        .collect()
                });
                (forms, file)
            }
            Listed::Tree(files) => files.get(i).map_or_else(
                || ([Vec::new(), Vec::new()], None),
                |(path, file)| ([path.clone(), Vec::new()], Some(*file)),
            ),
            Listed::Single(names, dict) => {
                let form = |n: usize| names.get(n).map(|n| vec![*n]).unwrap_or_default();
                ([form(0), form(1)], *dict)
            }
        }
    }

    /// Whether some app version can take file `i` for padding: it says so
    /// itself, its path has one of padding's usual names, or it has none.
    fn may_be_padding(&self, i: usize) -> bool {
        let (forms, file) = self.file(i);
        let attr = file.and_then(|f| f.get(b"attr")).and_then(|a| a.as_bytes());
        attr.is_some_and(|a| a.contains(&b'p'))
            || forms.iter().all(Vec::is_empty)
            || forms.iter().any(|path| is_padding_path(path))
    }
}

/// Whether a path has one of padding's usual names.
fn is_padding_path(path: &[&[u8]]) -> bool {
    path.first() == Some(&&b".pad"[..])
        || (path.last()).is_some_and(|s| s.starts_with(b"_____padding_file"))
}

/// Flattens a `file tree`, its keys in order, as metainfo does. Its depth
/// is bounded by the decode's.
fn walk<'v, 'a>(
    node: &'v Dict<'a>,
    prefix: &mut Vec<&'a [u8]>,
    out: &mut Vec<(Vec<&'a [u8]>, &'v Dict<'a>)>,
) {
    let mut entries: Vec<_> = node.iter().collect();
    entries.sort_by_key(|(k, _)| *k);
    for (name, child) in entries {
        let Some(child) = child.as_dict() else {
            continue;
        };
        prefix.push(name);
        match child.get(b"").and_then(|p| p.as_dict()) {
            Some(file) => out.push((prefix.clone(), file)),
            None => walk(child, prefix, out),
        }
        prefix.pop();
    }
}

/// Whether `row`'s name, its file paths and its padding marks are what some
/// app version could read from the dict `raw`. For text: `own`'s, or the
/// bytes of either form of the field (`name` or `name.utf-8`, `path` or
/// `path.utf-8`) decoded as UTF-8 or in one encoding for the whole torrent.
fn readings(row: &StoredFacts, own: &StoredFacts, raw: &[u8]) -> Read {
    let options = DecodeOptions::lenient()
        .with_limits(lodestar_bencode::Limits {
            max_depth: STORED_LIMITS.max_path_depth.saturating_add(8),
            max_items: STORED_LIMITS.max_items,
        })
        .with_max_bytes(STORED_LIMITS.decode_budget(raw.len()));
    // It was parsed under the same limits just before.
    let dict = lodestar_bencode::decode_with(raw, &options).ok();
    let dict = dict.as_ref().and_then(|v| v.as_dict());
    let names: Vec<&[u8]> = [&b"name"[..], b"name.utf-8"]
        .into_iter()
        .filter_map(|k| dict?.get(k)?.as_bytes())
        .collect();
    let listed = Listed::of(dict, &names);
    // Those a name may be in: the store takes no other (`name_raw_ok`).
    const NEVER: [&str; 4] = ["UTF-16BE", "UTF-16LE", "x-user-defined", "replacement"];
    let encodings = || {
        (0..=u8::MAX)
            .map_while(TextEncoding::from_id)
            .filter(|e| *e != TextEncoding::UTF8 && !NEVER.contains(&e.name()))
    };
    let reads = |e: TextEncoding, bytes: &[u8], text: &str| {
        TextEncoding::UTF8.decode(bytes) == text || e.decode(bytes) == text
    };
    let name = row.name == own.name
        || encodings().any(|e| names.iter().any(|bytes| reads(e, bytes, &row.name)));

    let pairs = || (row.files.files.iter().zip(&own.files.files)).enumerate();
    let marks =
        pairs().all(|(i, (a, b))| a.is_padding() == b.is_padding() || listed.may_be_padding(i));

    // The files whose path is neither the same text as `own`'s nor a form's
    // read as UTF-8: only these depend on the encoding.
    let (of_row, of_own) = (row.files.encoding, own.files.encoding);
    let is = |text: &[String], bytes: &[&[u8]], e: TextEncoding| {
        text.len() == bytes.len() && text.iter().zip(bytes).all(|(t, b)| reads(e, b, t))
    };
    let mut left: Vec<(usize, Vec<String>)> = Vec::new();
    for (i, (a, b)) in pairs() {
        if of_row == of_own && a.path == b.path {
            continue;
        }
        let text: Vec<String> = (a.path.iter())
            .map(|s| of_row.decode(s).into_owned())
            .collect();
        let as_own = text.len() == b.path.len()
            && text
                .iter()
                .zip(&b.path)
                .all(|(t, b)| *t == of_own.decode(b));
        let utf8 = |f: &Vec<&[u8]>| is(&text, f, TextEncoding::UTF8);
        let forms = listed.file(i).0;
        // Padding may have no path, and is given one by whoever stores it.
        let given = forms.iter().all(Vec::is_empty) && {
            let path: Vec<&[u8]> = text.iter().map(String::as_bytes).collect();
            is_padding_path(&path)
        };
        if !as_own && !given && !forms.iter().any(utf8) {
            left.push((i, text));
        }
    }
    let paths = left.is_empty()
        || encodings().any(|e| {
            (left.iter()).all(|(i, text)| listed.file(*i).0.iter().any(|f| is(text, f, e)))
        });
    Read { name, paths, marks }
}

/// Which fact a failed check found different.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mismatch {
    /// BEP 27's private bit.
    Private,
    /// The torrent's name.
    Name,
    /// Its total size or file count.
    Size,
    /// Its file list (paths, sizes, padding).
    Files,
    /// Its piece length or count, its info dict's size, or a swarm hash
    /// the row is stored under.
    Pieces,
    /// Another dict-derived flag.
    Flags,
    /// The dict hashes to the key but isn't metainfo the coordinator can
    /// parse, though the worker's record said it was.
    Invalid,
}

impl Mismatch {
    /// Its name in events and the API.
    pub fn as_str(self) -> &'static str {
        match self {
            Mismatch::Private => "private",
            Mismatch::Name => "name",
            Mismatch::Size => "size",
            Mismatch::Files => "files",
            Mismatch::Pieces => "pieces",
            Mismatch::Flags => "flags",
            Mismatch::Invalid => "invalid",
        }
    }
}

/// A picked result, waiting for its check.
#[derive(Debug, Clone)]
pub struct Claim {
    /// The key the worker was leased.
    pub key: InfoHash,
    /// The hash its record is stored under (its primary hash).
    pub primary: InfoHash,
    pub worker: WorkerId,
    /// The lease it came under.
    pub token: Token,
    /// The v2 hash it said, if any.
    pub v2: Option<[u8; 32]>,
    /// When it was offered, or put back.
    pub at: Instant,
    /// How often this server couldn't make its check.
    pub tries: u32,
    /// Another copy of it said something else.
    pub contradicted: bool,
}

impl Claim {
    /// When its check may start: once the row is in, or once it's time to
    /// try again.
    fn due(&self, settle: Duration) -> Instant {
        let again = (self.tries.checked_sub(1))
            .map(|n| RETRY.saturating_mul(2u32.saturating_pow(n)).min(RETRY_MOST));
        self.at + again.unwrap_or(settle)
    }
}

/// One worker's re-verification counts ([`ReverifyStats::worker`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkerChecks {
    /// Every result it sent, and the ones picked and not private.
    pub results: u64,
    pub picked: u64,
    /// Its picks this server never checked: a queue was full, or it had to
    /// put them off too often.
    pub dropped: u64,
    /// Its checks put off because this server couldn't make them then.
    pub put_off: u64,
    /// Its checks that ended passed, failed or unverifiable.
    pub checked: u64,
    /// Of those, the unverifiable ones.
    pub unverifiable: u64,
    /// Its picks whose row wasn't its own unverified one any more, or never
    /// stored.
    pub gone: u64,
    /// Whether it was flagged ([`FLAG_AFTER`]).
    pub flagged: bool,
    /// Whether it was told that its picks are mostly dropped.
    pub told_dropped: bool,
    /// Whether it was told that it contradicted itself.
    pub told_contradicted: bool,
}

impl WorkerChecks {
    /// The counts on top of `earlier`'s.
    fn since(&self, earlier: &WorkerChecks) -> WorkerChecks {
        WorkerChecks {
            results: self.results - earlier.results,
            picked: self.picked - earlier.picked,
            dropped: self.dropped - earlier.dropped,
            put_off: self.put_off - earlier.put_off,
            checked: self.checked - earlier.checked,
            unverifiable: self.unverifiable - earlier.unverifiable,
            gone: self.gone - earlier.gone,
            ..*self
        }
    }

    /// How many of 100,000 results were really checked: passed or failed.
    /// [`ONE_IN`] aims at 500.
    pub fn per_100k(&self) -> u64 {
        let judged = self.checked.saturating_sub(self.unverifiable);
        judged.saturating_mul(100_000) / self.results.max(1)
    }

    /// At least [`FLAG_AFTER`] picks, and [`FLAG_PERCENT`] % or more of
    /// them dropped.
    fn mostly_dropped(&self) -> bool {
        self.picked >= FLAG_AFTER
            && self.dropped.saturating_mul(100) >= self.picked.saturating_mul(FLAG_PERCENT)
    }

    /// At least [`FLAG_AFTER`] checks, and [`FLAG_PERCENT`] % or more of
    /// them unverifiable.
    fn mostly_unverifiable(&self) -> bool {
        self.checked >= FLAG_AFTER
            && self.unverifiable.saturating_mul(100) >= self.checked.saturating_mul(FLAG_PERCENT)
    }
}

/// What re-verification did, for tests and diagnostics.
#[derive(Debug, Default)]
pub struct ReverifyStats {
    /// Results the sampler picked, and those always checked because their
    /// key isn't their primary hash (counted in `sampled` too). Each once
    /// per worker, key and lease.
    pub sampled: AtomicU64,
    /// Copies of a picked result sent again under its lease, and those of
    /// them that said something else.
    pub repeated: AtomicU64,
    pub contradicted: AtomicU64,
    pub not_primary: AtomicU64,
    /// Picked results never checked because they're private (the worker's
    /// claim, the coordinator's own record of private-only sources, or the
    /// stored row's flags).
    pub skipped_private: AtomicU64,
    /// Picked results dropped because a queue was full, or put off
    /// [`TRIES`] times.
    pub dropped: AtomicU64,
    /// Checked results whose row was gone, verified already or another
    /// worker's by the time of the check, or never stored.
    pub gone: AtomicU64,
    /// Checks put off: this server had no connection, room or finder for
    /// them, was paused or couldn't use its store, or the row wasn't stored
    /// yet. Neither passed nor unverifiable; tried again later
    /// ([`RETRY`]).
    pub put_off: AtomicU64,
    /// Checks that got no dict, or one that hashes to none of the row's
    /// hashes.
    pub unverifiable: AtomicU64,
    /// Checks where every hash and fact matched, and the bit was cleared.
    pub passed: AtomicU64,
    /// Checks where a hash or fact differed.
    pub failed: AtomicU64,
    /// Checks that couldn't read or write the store.
    pub store_errors: AtomicU64,
    /// Workers flagged as mostly unverifiable.
    pub flagged: AtomicU64,
    /// Each worker's counts. One entry per worker that had a pick, and
    /// workers are the coordinator's own enrolled ones.
    workers: Mutex<HashMap<WorkerId, WorkerChecks>>,
}

impl ReverifyStats {
    /// `worker`'s counts.
    pub fn worker(&self, worker: WorkerId) -> WorkerChecks {
        lock(&self.workers)
            .get(&worker)
            .copied()
            .unwrap_or_default()
    }

    fn with_worker<T>(&self, worker: WorkerId, f: impl FnOnce(&mut WorkerChecks) -> T) -> T {
        f(lock(&self.workers).entry(worker).or_default())
    }
}

fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A pick's place in its worker's queue: the ones never tried before those
/// put back, each in [`Sampler::order`], then what tells two picks apart.
type Place = (bool, u64, InfoHash, Token);

fn place(claim: &Claim, order: u64) -> Place {
    (claim.tries > 0, order, claim.key, claim.token)
}

/// The picks waiting for their check: a queue per worker, and the order
/// the workers take their turns in.
#[derive(Debug)]
struct Pending {
    /// Each worker's, in the sampler's order.
    by_worker: HashMap<WorkerId, BTreeMap<Place, Claim>>,
    /// Each worker with a pick waiting, once, next turn first.
    turns: VecDeque<WorkerId>,
    total: usize,
    /// `false` once the [`Offers`] is dropped: what's queued drains.
    open: bool,
    /// What there is to tell of whom ([`Verdicts`]), for the run loop: the
    /// intake that finds it out does no more than count.
    news: BTreeSet<(WorkerId, News)>,
    /// The picks decided lately, dropped ones included.
    seen: HashMap<WorkerId, HashMap<(InfoHash, Token), Seen>>,
    /// When those past [`REMEMBER`] were last let go.
    swept: Option<Instant>,
}

/// Something to tell once per worker and run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum News {
    /// Its picks are mostly dropped.
    Dropped,
    /// It said two things of one key under one lease.
    Contradicted,
}

/// What was said of a pick when it was decided.
#[derive(Debug)]
struct Seen {
    said: [u8; 16],
    contradicted: bool,
    /// Its place among the worker's picks ([`Sampler::order`]).
    order: u64,
    /// When its last copy came.
    at: Instant,
}

/// What a pick is to the ones decided before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Copy {
    First,
    Same,
    /// Says something else than an earlier one.
    Other,
}

impl Pending {
    /// Looks `claim` up among the picks decided lately, and remembers it.
    /// Those past [`REMEMBER`] go once in that time, and at
    /// [`REMEMBER_MOST`] of a worker's; then the one highest in the
    /// sampler's order does.
    fn decide(&mut self, claim: &Claim, said: [u8; 16], order: u64) -> Copy {
        let lives = |s: &Seen| s.at + REMEMBER > claim.at;
        if (self.swept).is_none_or(|at| at + REMEMBER <= claim.at) {
            self.swept = Some(claim.at);
            self.seen.retain(|_, of| {
                of.retain(|_, s| lives(s));
                !of.is_empty()
            });
        }
        let of = self.seen.entry(claim.worker).or_default();
        let key = (claim.key, claim.token);
        if let Some(seen) = of.get_mut(&key) {
            seen.at = claim.at;
            if seen.said == said {
                return Copy::Same;
            }
            seen.contradicted = true;
            let of = self.by_worker.get_mut(&claim.worker);
            if let Some(of) = of {
                for tried in [false, true] {
                    if let Some(c) = of.get_mut(&(tried, order, claim.key, claim.token)) {
                        c.contradicted = true;
                    }
                }
            }
            return Copy::Other;
        }
        if of.len() >= REMEMBER_MOST {
            of.retain(|_, s| lives(s));
        }
        if of.len() >= REMEMBER_MOST
            && let Some(last) = of.iter().max_by_key(|(_, s)| s.order).map(|(k, _)| *k)
        {
            of.remove(&last);
        }
        let seen = Seen {
            said,
            contradicted: false,
            order,
            at: claim.at,
        };
        of.insert(key, seen);
        Copy::First
    }

    /// Counts a pick of `worker`'s dropped for lack of room.
    fn dropped(&mut self, worker: WorkerId, stats: &ReverifyStats) {
        bump(&stats.dropped);
        let mostly = stats.with_worker(worker, |c| {
            c.dropped += 1;
            c.mostly_dropped()
        });
        if mostly {
            self.news.insert((worker, News::Dropped));
        }
    }

    /// Whether the worker is known to have said two things of `claim`'s
    /// key under its lease.
    fn contradicted(&self, claim: &Claim) -> bool {
        claim.contradicted
            || (self.seen.get(&claim.worker))
                .and_then(|of| of.get(&(claim.key, claim.token)))
                .is_some_and(|s| s.contradicted)
    }

    /// Queues `claim` again at `order`, for a later try, and with it what
    /// is known of its lease, which is remembered for less long. Returns
    /// whose pick was dropped, as [`push`](Self::push) does.
    fn put_back(&mut self, mut claim: Claim, order: u64) -> Option<WorkerId> {
        claim.tries += 1;
        claim.at = Instant::now();
        claim.contradicted |= self.contradicted(&claim);
        self.push(claim, order)
    }

    /// Queues `claim` at `order`; one that waits already stays as it is.
    /// Past [`PER_WORKER`] of its worker's, the last of them in order goes;
    /// past [`QUEUE`] in all, the last of the worker with the most. Returns
    /// whose pick was dropped, which can be this one.
    fn push(&mut self, claim: Claim, order: u64) -> Option<WorkerId> {
        let w = claim.worker;
        let place = place(&claim, order);
        let of = self.by_worker.entry(w).or_default();
        let other = (!place.0, place.1, place.2, place.3);
        if of.contains_key(&place) || of.contains_key(&other) {
            return None;
        }
        if of.is_empty() {
            self.turns.push_back(w);
        }
        of.insert(place, claim);
        self.total += 1;
        let full = of.len() > PER_WORKER;
        let from = if full {
            w
        } else if self.total > QUEUE {
            let most = self.by_worker.iter().max_by_key(|(w, of)| (of.len(), **w));
            most.map_or(w, |(w, _)| *w)
        } else {
            return None;
        };
        let of = self.by_worker.get_mut(&from)?;
        of.pop_last()?;
        self.total -= 1;
        if of.is_empty() {
            self.by_worker.remove(&from);
            self.turns.retain(|w| *w != from);
        }
        Some(from)
    }

    /// The first pick in order that's `due`, of the first worker in turn
    /// with room for another check; that worker's turn then goes to the
    /// back.
    fn take(
        &mut self,
        room: impl Fn(&WorkerId) -> bool,
        due: impl Fn(&Claim) -> bool,
    ) -> Option<(Claim, u64)> {
        let (i, place) = self.turns.iter().enumerate().find_map(|(i, w)| {
            let of = room(w).then(|| self.by_worker.get(w)).flatten()?;
            let (place, _) = of.iter().find(|(_, c)| due(c))?;
            Some((i, *place))
        })?;
        let w = self.turns.remove(i)?;
        let of = self.by_worker.get_mut(&w)?;
        let claim = of.remove(&place)?;
        self.total -= 1;
        if of.is_empty() {
            self.by_worker.remove(&w);
        } else {
            self.turns.push_back(w);
        }
        Some((claim, place.1))
    }

    /// The earliest that a pick of a worker with room comes due.
    fn first_due(&self, room: impl Fn(&WorkerId) -> bool, settle: Duration) -> Option<Instant> {
        (self.by_worker.iter())
            .filter(|(w, _)| room(w))
            .flat_map(|(_, of)| of.values().map(|c| c.due(settle)))
            .min()
    }
}

/// What [`Offers`] and its [`Queue`] share.
#[derive(Debug)]
struct Shared {
    pending: Mutex<Pending>,
    /// A pick was queued, or the offers were dropped.
    wake: Notify,
}

/// The remote intake's side: picks results and queues them for their
/// check.
#[derive(Debug)]
pub struct Offers {
    sampler: Arc<Sampler>,
    shared: Arc<Shared>,
    stop: watch::Sender<bool>,
    stats: Arc<ReverifyStats>,
}

/// The checking side of [`Offers::channel`], for [`Reverifier::run`].
#[derive(Debug)]
pub struct Queue {
    shared: Arc<Shared>,
    stop: watch::Receiver<bool>,
    /// What each worker's counts were when the last day was told: at first,
    /// what an earlier run over the same stats counted.
    told: HashMap<WorkerId, WorkerChecks>,
}

impl Queue {
    /// The next queued pick, workers in turn, without waiting for it to
    /// be due.
    pub fn try_recv(&mut self) -> Result<Claim, mpsc::error::TryRecvError> {
        let mut p = lock(&self.shared.pending);
        match p.take(|_| true, |_| true) {
            Some((c, _)) => Ok(c),
            None if p.open => Err(mpsc::error::TryRecvError::Empty),
            None => Err(mpsc::error::TryRecvError::Disconnected),
        }
    }
}

impl Offers {
    /// Offers and the queue's checking end, for [`Reverifier::run`].
    pub fn channel(sampler: Arc<Sampler>, stats: Arc<ReverifyStats>) -> (Offers, Queue) {
        let shared = Arc::new(Shared {
            pending: Mutex::new(Pending {
                by_worker: HashMap::new(),
                turns: VecDeque::new(),
                total: 0,
                open: true,
                news: BTreeSet::new(),
                seen: HashMap::new(),
                swept: None,
            }),
            wake: Notify::new(),
        });
        let (stop, stopped) = watch::channel(false);
        let told = lock(&stats.workers).clone();
        (
            Offers {
                sampler,
                shared: shared.clone(),
                stop,
                stats,
            },
            Queue {
                shared,
                stop: stopped,
                told,
            },
        )
    }

    /// Stops the checks at once: those waiting or fetching end, and the rest
    /// of the queue is dropped (the server or the pipeline closed).
    /// Dropping the `Offers` without this lets the queue drain.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    /// Offers one result handed to the writer: `worker`'s record of `key`
    /// under the lease `token`,
    /// prepared as `torrent` with `files`. `private_source`: only private
    /// sources reported the key, by the coordinator's own record. A
    /// result whose key isn't `torrent`'s primary hash is always picked.
    pub fn offer(
        &self,
        key: InfoHash,
        token: Token,
        worker: WorkerId,
        torrent: &Prepared,
        files: &[FileInfo],
        private_source: bool,
    ) {
        // Checked whatever the sampler says. The remote intake hands such
        // results to the built-in worker and offers none of them; any other
        // caller's are checked.
        self.stats.with_worker(worker, |c| c.results += 1);
        let not_primary = key != torrent.info_hash;
        if !not_primary && !self.sampler.picks(&key) {
            return;
        }
        let claim = Claim {
            key,
            primary: torrent.info_hash,
            worker,
            token,
            v2: torrent.info_hash_v2.map(|h| h.0),
            at: Instant::now(),
            tries: 0,
            contradicted: false,
        };
        let order = self.sampler.order(&key);
        let said = self.sampler.said(torrent, files);
        let mut pending = lock(&self.shared.pending);
        match pending.decide(&claim, said, order) {
            Copy::First => {}
            copy => {
                bump(&self.stats.repeated);
                if copy == Copy::Other {
                    bump(&self.stats.contradicted);
                    pending.news.insert((worker, News::Contradicted));
                    self.shared.wake.notify_one();
                }
                return;
            }
        }
        bump(&self.stats.sampled);
        if not_primary {
            bump(&self.stats.not_primary);
        }
        if private_source || torrent.flags & (flags::PRIVATE | flags::PRIVATE_SOURCE) != 0 {
            bump(&self.stats.skipped_private);
            return;
        }
        self.stats.with_worker(worker, |c| c.picked += 1);
        if let Some(w) = pending.push(claim, order) {
            pending.dropped(w, &self.stats);
        }
        self.shared.wake.notify_one();
    }
}

impl Drop for Offers {
    fn drop(&mut self) {
        lock(&self.shared.pending).open = false;
        self.shared.wake.notify_one();
    }
}

/// One of [`PoolRefetch::dialing`]'s places, kept with the dict it fetched
/// until its check is done: so many dicts are held at once, and no more.
#[derive(Debug, Default)]
pub struct Turn {
    _place: Option<OwnedSemaphorePermit>,
}

impl From<OwnedSemaphorePermit> for Turn {
    fn from(place: OwnedSemaphorePermit) -> Turn {
        Turn {
            _place: Some(place),
        }
    }
}

impl PartialEq for Turn {
    fn eq(&self, _: &Turn) -> bool {
        true
    }
}

impl Eq for Turn {}

/// What came of fetching a dict for a check.
#[derive(Debug, PartialEq, Eq)]
pub enum Refetched {
    Dict(Vec<u8>, Turn),
    /// Nobody has it: no peers, or none of those tried gave it.
    NoDict,
    /// This server couldn't try: paused, out of connections, room or
    /// finders, or no peer known is one it may dial. It says nothing of the
    /// worker.
    NotNow,
}

/// Fetches a key's info dict for a check, with the coordinator's own
/// fetcher.
pub trait Refetch: Send + Sync + 'static {
    fn refetch(&self, key: InfoHash) -> BoxFuture<'static, Refetched>;
}

/// The production [`Refetch`]: peers from the coordinator's own peer
/// finders (one lookup each, no permit, as the pool's lookups without
/// coordinated admission), then up to [`PEERS`] of them,
/// [`PEERS_AT_ONCE`] at a time, on the fetch pool's own connections
/// ([`PoolHandle::fetch_outside`]): they count at its caps, and a paused
/// crawl, or one whose VPN is down, dials nobody. The fetcher keeps its
/// options: the metadata size cap, the timeouts, the network policy's
/// address checks and the interface binding.
#[derive(Clone)]
pub struct PoolRefetch {
    pub pool: PoolHandle,
    /// Asked which peers may be dialled at all; the pool fetches.
    pub fetcher: Arc<dyn Fetcher>,
    pub finders: Vec<mpsc::Sender<PeerRequest>>,
    pub lookup_wait: Duration,
    pub dial_wait: Duration,
    pub peers: usize,
    /// [`DIALING`] of them.
    pub dialing: Arc<Semaphore>,
}

impl std::fmt::Debug for PoolRefetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PoolRefetch")
            .field("finders", &self.finders.len())
            .finish_non_exhaustive()
    }
}

impl PoolRefetch {
    /// The peers the finders give for `key`, or `None` when none of them
    /// answered in time.
    async fn look_up(&self, key: InfoHash) -> Option<Vec<SocketAddr>> {
        let deadline = Instant::now() + self.lookup_wait;
        let mut admits = Vec::new();
        for finder in &self.finders {
            let (admit, rx) = oneshot::channel();
            let request = PeerRequest {
                key,
                admit,
                session: None,
                permit: None,
                ask: None,
            };
            if finder.try_send(request).is_ok() {
                admits.push(rx);
            }
        }
        let mut peers = None;
        for admit in admits {
            if let Ok(Ok(Some(answer))) = timeout_at(deadline, admit).await
                && let Ok(Ok(found)) = timeout_at(deadline, answer).await
            {
                peers.get_or_insert_with(Vec::new).extend(found);
            }
        }
        peers
    }

    async fn fetch(self, key: InfoHash) -> Refetched {
        let before = self.pool.pauses();
        if before.0 {
            return Refetched::NotNow;
        }
        let Some(mut peers) = self.look_up(key).await else {
            return Refetched::NotNow;
        };
        let nobody = peers.is_empty();
        let mut seen = std::collections::HashSet::new();
        peers.retain(|p| seen.insert(*p) && self.fetcher.allows(*p));
        let mut peers = peers.into_iter().take(ASKED);
        let Ok(turn) = self.dialing.clone().acquire_owned().await else {
            return Refetched::NotNow;
        };
        // Dropped with this future, whose slots then go back.
        let mut trying: JoinSet<Outside> = JoinSet::new();
        // Peers that didn't give it, and those this server had no room for:
        // the next one may do with less.
        let (mut failed, mut short) = (0, 0);
        loop {
            while trying.len() < PEERS_AT_ONCE
                && failed + short + trying.len() < self.peers
                && let Some(peer) = peers.next()
            {
                let (pool, wait) = (self.pool.clone(), self.dial_wait);
                trying.spawn(async move { pool.fetch_outside(peer, key, wait).await });
            }
            match trying.join_next().await {
                None => break,
                Some(Ok(Outside::Fetched(raw))) => {
                    return Refetched::Dict(raw, turn.into());
                }
                Some(Ok(Outside::NotNow)) => short += 1,
                // Another install's to dial: the next one.
                Some(Ok(Outside::NotAllowed)) => {}
                // The peer's failure, its address kept busy, or a fetch's
                // own panic: the next one.
                Some(Ok(Outside::Failed(_) | Outside::AtCap) | Err(_)) => failed += 1,
            }
        }
        // Nobody has it: no peer is known, or those tried didn't give it.
        if short > 0 || (failed == 0 && !nobody) || self.pool.pauses() != before {
            Refetched::NotNow
        } else {
            Refetched::NoDict
        }
    }
}

impl Refetch for PoolRefetch {
    fn refetch(&self, key: InfoHash) -> BoxFuture<'static, Refetched> {
        Box::pin(self.clone().fetch(key))
    }
}

/// The content-safety floor's refusal of a key's hashes (the floor's hash
/// list, a subscribed list that drops, a held hash): a refused key is
/// never fetched, and counts as unverifiable.
pub type Floor = Arc<dyn Fn(&[[u8; 20]]) -> bool + Send + Sync>;

/// Where re-verification's verdicts go.
pub trait Verdicts: Send + Sync + 'static {
    /// A check failed: that worker, and only it, is quarantined.
    fn failed(&self, worker: WorkerId, mismatch: Mismatch) -> BoxFuture<'static, ()>;

    /// `worker`'s checks are mostly unverifiable ([`FLAG_AFTER`]): `checked`
    /// of them done, `unverifiable` of those. Called once per worker per
    /// run. Nothing by default.
    fn flagged(&self, worker: WorkerId, checked: u64, unverifiable: u64) {
        let _ = (worker, checked, unverifiable);
    }

    /// Most of `worker`'s `picked` results weren't checked, for lack of
    /// room here: `dropped` of them. As [`flagged`](Self::flagged)
    /// otherwise.
    fn mostly_dropped(&self, worker: WorkerId, picked: u64, dropped: u64) {
        let _ = (worker, picked, dropped);
    }

    /// `worker` said two things of one torrent under one lease. Once per
    /// worker per run.
    fn contradicted(&self, worker: WorkerId) {
        let _ = worker;
    }

    /// What was really checked of `worker`'s results since the last time
    /// ([`TOLD_EVERY`]), when it sent any.
    fn told(&self, worker: WorkerId, day: WorkerChecks) {
        let _ = (worker, day);
    }
}

/// Checks the offered results, up to [`CHECKS`] at once, until the
/// [`Offers`] is dropped (the queue drains) or stopped ([`Offers::stop`]).
pub struct Reverifier {
    /// The node's parse pool; a refetched dict is parsed within it under
    /// [`STORED_LIMITS`](crate::parse::STORED_LIMITS).
    pub parses: Parses,
    pub refetch: Arc<dyn Refetch>,
    pub verdicts: Arc<dyn Verdicts>,
    pub floor: Floor,
    /// Its own connection.
    pub store: Store,
    pub stats: Arc<ReverifyStats>,
    /// [`SETTLE`] in production.
    pub settle: Duration,
}

impl std::fmt::Debug for Reverifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reverifier").finish_non_exhaustive()
    }
}

/// What a check found.
enum Found {
    /// It says nothing of the row: unverifiable.
    Skip,
    /// No room to read it now.
    Busy,
    /// What a commit of it would store.
    Own(Box<StoredFacts>),
    Differs(Mismatch),
}

/// How a check ended, for its worker's counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// Passed or failed.
    Judged,
    Unverifiable,
    /// Not checked: the row isn't this worker's to check any more.
    Gone,
    /// The row isn't stored: not yet, or never.
    Unstored,
    /// Not checked: private, or stopped.
    Other,
    /// This server couldn't: to be tried again.
    NotNow,
}

impl Reverifier {
    pub async fn run(self, queue: Queue) {
        let Queue {
            shared,
            mut stop,
            mut told,
        } = queue;
        let settle = self.settle;
        let checks = Arc::new(Checks {
            parses: self.parses,
            store: Arc::new(Mutex::new(self.store)),
            shared: shared.clone(),
            refetch: self.refetch,
            verdicts: self.verdicts,
            floor: self.floor,
            stats: self.stats,
            stop: stop.clone(),
        });
        let mut running: JoinSet<Outcome> = JoinSet::new();
        // Each running check's pick, to put back when it couldn't be made.
        let mut picks: HashMap<tokio::task::Id, (Claim, u64)> = HashMap::new();
        let mut busy: HashMap<WorkerId, usize> = HashMap::new();
        let mut tell_at = Instant::now() + TOLD_EVERY;
        loop {
            let now = Instant::now();
            let (next, done, news) = {
                let mut p = lock(&shared.pending);
                while running.len() < CHECKS {
                    let room = |w: &WorkerId| has_room(&busy, w);
                    let Some((claim, order)) = p.take(room, |c| c.due(settle) <= now) else {
                        break;
                    };
                    *busy.entry(claim.worker).or_insert(0) += 1;
                    let (c, pick) = (checks.clone(), claim.clone());
                    let id = running.spawn(async move { c.check(claim).await }).id();
                    picks.insert(id, (pick, order));
                }
                (
                    next_wake(&p, &busy, running.len(), settle),
                    !p.open && p.total == 0,
                    std::mem::take(&mut p.news),
                )
            };
            for (w, what) in news {
                checks.tell(w, what);
            }
            if done && running.is_empty() {
                return;
            }
            if now >= tell_at {
                checks.tell_day(&mut told);
                tell_at = now + TOLD_EVERY;
            }
            tokio::select! {
                biased;
                () = stopped(&mut stop) => {
                    // Each check ends its own network part at the stop; the
                    // store's and a verdict's finish.
                    while running.join_next().await.is_some() {}
                    return;
                }
                Some(ended) = running.join_next_with_id() => {
                    let (id, outcome) = match ended {
                        Ok((id, outcome)) => (id, outcome),
                        // Its own panic says nothing of the worker.
                        Err(e) => (e.id(), Outcome::NotNow),
                    };
                    if let Some((claim, order)) = picks.remove(&id) {
                        let w = claim.worker;
                        if let Some(n) = busy.get_mut(&w) {
                            *n -= 1;
                            if *n == 0 {
                                busy.remove(&w);
                            }
                        }
                        match outcome {
                            Outcome::NotNow => checks.put_back(claim, order, TRIES),
                            Outcome::Unstored => checks.put_back(claim, order, TRIES_UNSTORED),
                            outcome => checks.counted(w, outcome),
                        }
                    }
                }
                () = shared.wake.notified() => {}
                () = sleep_until_some(next) => {}
                () = tokio::time::sleep_until(tell_at) => {}
            }
        }
    }
}

/// Whether another of `worker`'s checks may start beside the `busy` ones.
fn has_room(busy: &HashMap<WorkerId, usize>, worker: &WorkerId) -> bool {
    busy.get(worker).is_none_or(|n| *n < CHECKS_EACH)
}

/// When the run loop next looks for a due pick by the clock: the first
/// pick of a worker with room for another check comes due, while a slot is
/// free. With every slot taken, a check's end wakes the loop.
fn next_wake(
    p: &Pending,
    busy: &HashMap<WorkerId, usize>,
    running: usize,
    settle: Duration,
) -> Option<Instant> {
    (running < CHECKS)
        .then(|| p.first_due(|w| has_room(busy, w), settle))
        .flatten()
}

/// Resolves at `at`; never when there's none.
async fn sleep_until_some(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Resolves once [`Offers::stop`] is called; never when the offers are
/// only dropped (the queue drains).
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let gone = stop.wait_for(|stopped| *stopped).await.is_err();
    if gone {
        std::future::pending::<()>().await;
    }
}

/// [`Reverifier`]'s state while it runs, shared by its checks: the store
/// is used on a blocking thread, one call at a time.
struct Checks {
    parses: Parses,
    store: Arc<Mutex<Store>>,
    shared: Arc<Shared>,
    refetch: Arc<dyn Refetch>,
    verdicts: Arc<dyn Verdicts>,
    floor: Floor,
    stats: Arc<ReverifyStats>,
    stop: watch::Receiver<bool>,
}

impl Checks {
    /// `f` on the store, on a blocking thread.
    async fn with_store<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store) -> T + Send + 'static,
    ) -> T {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || f(&mut lock(&store)))
            .await
            .expect("re-verification store task")
    }

    /// Adds a check's `outcome` to `worker`'s counts, and flags the worker
    /// the first time they're mostly unverifiable.
    fn counted(&self, worker: WorkerId, outcome: Outcome) {
        match outcome {
            Outcome::Judged | Outcome::Unverifiable => {}
            Outcome::Gone | Outcome::Unstored => {
                bump(&self.stats.gone);
                self.stats.with_worker(worker, |c| c.gone += 1);
                return;
            }
            Outcome::Other | Outcome::NotNow => return,
        }
        let flag = self.stats.with_worker(worker, |c| {
            c.checked += 1;
            if outcome == Outcome::Unverifiable {
                c.unverifiable += 1;
            }
            let flag = !c.flagged && c.mostly_unverifiable();
            c.flagged |= flag;
            flag.then_some((c.checked, c.unverifiable))
        });
        if let Some((checked, unverifiable)) = flag {
            bump(&self.stats.flagged);
            self.verdicts.flagged(worker, checked, unverifiable);
        }
    }

    /// Puts back a pick whose check this server couldn't make: neither
    /// passed nor unverifiable, and nothing against its worker. What waits
    /// stays bounded, and a pick dropped for it is counted, as is this one
    /// once it was put off `most` times: as dropped, or as gone when its
    /// row was never stored.
    fn put_back(&self, claim: Claim, order: u64, most: u32) {
        let w = claim.worker;
        let mut p = lock(&self.shared.pending);
        // Closed: the queue only drains now.
        if !p.open || claim.tries >= most {
            if most == TRIES_UNSTORED {
                self.counted(w, Outcome::Unstored);
            } else if p.open {
                p.dropped(w, &self.stats);
            }
            return;
        }
        bump(&self.stats.put_off);
        self.stats.with_worker(w, |c| c.put_off += 1);
        if let Some(w) = p.put_back(claim, order) {
            p.dropped(w, &self.stats);
        }
    }

    /// Tells `what` of `worker`, once per run.
    fn tell(&self, worker: WorkerId, what: News) {
        let (first, picked, dropped) = self.stats.with_worker(worker, |c| {
            let told = match what {
                News::Dropped => &mut c.told_dropped,
                News::Contradicted => &mut c.told_contradicted,
            };
            (!std::mem::replace(told, true), c.picked, c.dropped)
        });
        match what {
            _ if !first => {}
            News::Dropped => self.verdicts.mostly_dropped(worker, picked, dropped),
            News::Contradicted => self.verdicts.contradicted(worker),
        }
    }

    /// Tells what was checked of each worker's results since `last`, which
    /// becomes now.
    fn tell_day(&self, last: &mut HashMap<WorkerId, WorkerChecks>) {
        let now = lock(&self.stats.workers).clone();
        for (&w, c) in &now {
            let day = c.since(&last.get(&w).copied().unwrap_or_default());
            if day.results > 0 {
                self.verdicts.told(w, day);
            }
        }
        *last = now;
    }

    fn unverifiable(&self) -> Outcome {
        bump(&self.stats.unverifiable);
        Outcome::Unverifiable
    }

    async fn check(&self, claim: Claim) -> Outcome {
        let (key, primary, worker) = (claim.key.0, claim.primary.0, claim.worker.0);
        // The row stored under the primary hash, the hashes it's stored
        // under, and every hash it goes by (a hybrid's pair, a hold on its
        // partner) for the floor.
        let row = self
            .with_store(move |s| -> Result<_, lodestar_store::Error> {
                let row = s.remote_unverified(&primary, worker)?;
                let RemoteRow::Pending(id) = row else {
                    return Ok((row, None, false));
                };
                let Some(stored) = s.stored_hashes(id)? else {
                    return Ok((RemoteRow::NotStored, None, false));
                };
                let mut hashes = stored.swarm();
                let pairs = s.torrent_swarm_hashes(id)?.unwrap_or_default();
                for h in pairs.into_iter().chain([key]) {
                    if !hashes.contains(&h) {
                        hashes.push(h);
                    }
                }
                let held = s.held_with_partners(&hashes)?;
                Ok((RemoteRow::Pending(id), Some((stored, hashes)), held))
            })
            .await;
        let stored = match row {
            Ok((RemoteRow::Pending(_), Some((stored, hashes)), held)) => {
                if held || (self.floor)(&hashes) {
                    return self.unverifiable();
                }
                stored
            }
            Ok((RemoteRow::NotStored, ..)) => return Outcome::Unstored,
            Ok((row, ..)) => return self.left(&row),
            Err(_) => return self.store_error(),
        };
        // The network part ends at a stop; the store's and a verdict's
        // never start half-way.
        let mut stop = self.stop.clone();
        let mut fetched = None;
        for by in lookups(&claim) {
            let raw = tokio::select! {
                biased;
                () = stopped(&mut stop) => return Outcome::Other,
                raw = self.refetch.refetch(by) => raw,
            };
            match raw {
                Refetched::Dict(raw, turn) => {
                    fetched = Some((by, raw, turn));
                    break;
                }
                Refetched::NoDict => {}
                Refetched::NotNow => return Outcome::NotNow,
            }
        }
        let Some((by, raw, _turn)) = fetched else {
            return self.unverifiable();
        };
        // Off the store's lock: it can wait for room to parse in.
        let parses = self.parses.clone();
        let mut preparer = self.with_store(|s| s.preparer()).await;
        let (found, raw) = tokio::task::spawn_blocking(move || {
            let found = judge(&mut preparer, &parses, &by, &stored, &raw);
            (found, raw)
        })
        .await
        .expect("re-verification read task");
        let own = match found {
            Found::Own(own) => own,
            Found::Skip => return self.unverifiable(),
            Found::Busy => return Outcome::NotNow,
            Found::Differs(m) => return self.failed(&claim, m).await,
        };
        let (settled, own) = self
            .with_store(move |s| (s.settle_remote(&primary, worker, &own), own))
            .await;
        match settled {
            Ok(Settled::Cleared(_)) => {
                bump(&self.stats.passed);
                Outcome::Judged
            }
            Ok(Settled::Differs(row)) => {
                let mut row = *row;
                // The one content column this server clears itself: a v2
                // hash that another row holds, or that another dict
                // disproved. The rest of the row decides.
                if row.hashes.v2.is_none()
                    && row.flags & (flags::V2 | flags::HYBRID) == 0
                    && claim.v2 == own.hashes.v2
                    && !lock(&self.shared.pending).contradicted(&claim)
                {
                    row.hashes.v2 = own.hashes.v2;
                    row.flags |= own.flags & (flags::V2 | flags::HYBRID);
                }
                // Off the store's lock too.
                let parses = self.parses.clone();
                let found = tokio::task::spawn_blocking(move || {
                    let _held = parses.reserve_for(&STORED_LIMITS, raw.len()).ok()?;
                    Some(differs(&row, &own, &raw))
                })
                .await
                .expect("re-verification compare task");
                match found {
                    Some(Some(m)) => self.failed(&claim, m).await,
                    Some(None) => self.unverifiable(),
                    None => Outcome::NotNow,
                }
            }
            Ok(Settled::Left(row)) => self.left(&row),
            Err(_) => self.store_error(),
        }
    }

    /// The row is no longer the worker's to check.
    fn left(&self, row: &RemoteRow) -> Outcome {
        if *row == RemoteRow::Private {
            bump(&self.stats.skipped_private);
            return Outcome::Other;
        }
        Outcome::Gone
    }

    fn store_error(&self) -> Outcome {
        bump(&self.stats.store_errors);
        Outcome::NotNow
    }

    /// The verdict on `claim`'s row, if it's still there: it may have gone
    /// while the dict was fetched and read, or waited for room.
    async fn failed(&self, claim: &Claim, mismatch: Mismatch) -> Outcome {
        let (primary, worker) = (claim.primary.0, claim.worker.0);
        let row = self.with_store(move |s| s.remote_unverified(&primary, worker));
        match row.await {
            Ok(RemoteRow::Pending(_)) => {}
            Ok(row) => return self.left(&row),
            Err(_) => return self.store_error(),
        }
        bump(&self.stats.failed);
        self.verdicts.failed(claim.worker, mismatch).await;
        Outcome::Judged
    }
}

/// The hashes a check looks up on the coordinator's own peer finders, in
/// turn: the key the worker was leased, which a public source reported
/// (§18.7). The dict that comes back must hash to every one of the row's
/// stored hashes ([`judge`]).
fn lookups(claim: &Claim) -> Vec<InfoHash> {
    vec![claim.key]
}

/// The coordinator's own reading of `raw`, fetched by `by`, for the row
/// under the `stored` hashes.
fn judge(
    preparer: &mut Preparer,
    parses: &Parses,
    by: &InfoHash,
    stored: &StoredHashes,
    raw: &[u8],
) -> Found {
    // Only bytes that hash to the hash they were fetched by say anything
    // about the row. The fetcher checks it too; this doesn't rely on any
    // [`Refetch`] having done so.
    if !hashes_to(raw, by) {
        return Found::Skip;
    }
    // A stored dict's limits: whatever the worker could store, this reads.
    // The coordinator's own limits or room, not the worker's:
    // unverifiable, never a fail.
    if raw.len() > STORED_LIMITS.max_info_bytes {
        return Found::Skip;
    }
    let _held = match parses.reserve_for(&STORED_LIMITS, raw.len()) {
        Ok(held) => held,
        Err(Refused::Busy) => return Found::Busy,
        Err(_) => return Found::Skip,
    };
    let opts = ParseOptions {
        limits: STORED_LIMITS,
        encoding_hint: None,
    };
    let info = match Info::parse_with(raw, &opts) {
        Ok(info) => info,
        // What does hash to the key but isn't an info dict in any reading
        // can't be what the worker's record described.
        Err(e) if !e.is_oversize() && unreadable(&e) => {
            return Found::Differs(Mismatch::Invalid);
        }
        // Another version may take what this one refuses.
        Err(_) => return Found::Skip,
    };
    // The dict hashes to one of the row's hashes: its own must be the one
    // the row is stored under.
    if info.primary_hash().0 != stored.primary {
        return Found::Differs(Mismatch::Pieces);
    }
    // A failure here is the coordinator's own (compressing the file list,
    // its limits), not the worker's: unverifiable, never a fail.
    match preparer.prepare(&info, Some(raw)) {
        Ok(own) => Found::Own(Box::new(StoredFacts::of(&own, &info))),
        Err(_) => Found::Skip,
    }
}

/// Whether `e` says the bytes aren't an info dict in any app version: no
/// bencode at all, or a field every version needs that's missing or of
/// another type.
fn unreadable(e: &lodestar_metainfo::Error) -> bool {
    use lodestar_bencode::ErrorKind::{InvalidLength, UnexpectedByte, UnexpectedEof};
    use lodestar_metainfo::Error;
    const NEEDED: [&str; 7] = [
        "info",
        "name",
        "piece length",
        "pieces",
        "files",
        "length or files",
        "file tree",
    ];
    match e {
        Error::Bencode(e) => matches!(e.kind, UnexpectedEof | UnexpectedByte(_) | InvalidLength),
        Error::MissingField(field) | Error::WrongType { field, .. } => NEEDED.contains(field),
        _ => false,
    }
}

/// Whether `raw` hashes to `key`: its SHA-1 (a v1 or hybrid key) or its
/// truncated SHA-256 (a v2 key).
fn hashes_to(raw: &[u8], key: &InfoHash) -> bool {
    use sha1::Digest as _;
    let v1: [u8; 20] = sha1::Sha1::digest(raw).into();
    v1 == key.0 || sha2::Sha256::digest(raw)[..20] == key.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::tests::dict;
    use lodestar_metainfo::FileAttrs;

    fn claim(worker: u32, i: u32, at: Instant) -> Claim {
        let mut key = [0; 20];
        key[..4].copy_from_slice(&i.to_le_bytes());
        Claim {
            key: InfoHash(key),
            primary: InfoHash(key),
            worker: WorkerId(worker),
            token: Token(1),
            v2: None,
            at,
            tries: 0,
            contradicted: false,
        }
    }

    fn channel() -> (Offers, Queue) {
        let sampler = Arc::new(Sampler::new([7; 16], 1));
        Offers::channel(sampler, Arc::new(ReverifyStats::default()))
    }

    /// The run loop sleeps until a pick comes due only while a slot is
    /// free; with every slot taken, it waits for a check to end. Workers
    /// with no room for another check don't count.
    #[test]
    fn the_loop_waits_by_the_clock_only_with_a_free_slot() {
        let (_offers, queue) = channel();
        let mut p = lock(&queue.shared.pending);
        let start = Instant::now();
        for w in 0..3 {
            let at = start + Duration::from_secs(u64::from(w));
            assert_eq!(p.push(claim(w, 1, at), 0), None);
        }
        let settle = Duration::from_secs(5);
        let mut busy = HashMap::from([(WorkerId(0), CHECKS_EACH - 1)]);
        assert_eq!(next_wake(&p, &busy, 3, settle), Some(start + settle));
        busy.insert(WorkerId(0), CHECKS_EACH);
        let second = start + Duration::from_secs(1) + settle;
        assert_eq!(next_wake(&p, &busy, 4, settle), Some(second));
        assert_eq!(next_wake(&p, &busy, CHECKS, settle), None);
        busy.extend([(WorkerId(1), CHECKS_EACH), (WorkerId(2), CHECKS_EACH)]);
        assert_eq!(next_wake(&p, &busy, 4, settle), None);
    }

    /// A pick that couldn't be checked comes due later each time, up to a
    /// limit, whatever the settle time.
    #[test]
    fn a_pick_put_back_waits_longer_each_time() {
        let at = Instant::now();
        let mut c = claim(1, 1, at);
        let settle = Duration::from_secs(5);
        assert_eq!(c.due(settle), at + settle);
        for (tries, secs) in [
            (1, 60),
            (2, 120),
            (3, 240),
            (6, 1920),
            (7, 3600),
            (99, 3600),
        ] {
            c.tries = tries;
            assert_eq!(c.due(settle), at + Duration::from_secs(secs), "{tries}");
        }
    }

    /// Past the bounds, the picks kept are the first in the sampler's
    /// order, whenever they came, and past the whole queue's the worker
    /// with the most gives one up.
    #[test]
    fn a_full_queue_keeps_the_first_in_order() {
        let (_offers, queue) = channel();
        let mut p = lock(&queue.shared.pending);
        let at = Instant::now();
        let most = PER_WORKER as u32;
        let me = Some(WorkerId(1));
        for i in 0..most {
            assert_eq!(p.push(claim(1, i, at), 1_000 + u64::from(i)), None);
        }
        // A later one goes itself; an earlier one takes the last's place.
        assert_eq!(p.push(claim(1, 9_000, at), 9_000), me);
        assert_eq!(p.push(claim(1, 9_001, at), 5), me);
        assert_eq!(p.total, PER_WORKER);
        let orders: Vec<u64> = p.by_worker[&WorkerId(1)].keys().map(|k| k.1).collect();
        assert_eq!(orders[0], 5);
        assert_eq!(orders[PER_WORKER - 1], 1_000 + u64::from(most) - 2);
        // Others fill the whole queue; one more is taken from the fullest.
        let mut w = 2;
        while p.total < QUEUE {
            assert_eq!(p.push(claim(w, w, at), 1), None);
            w += 1;
        }
        assert_eq!(p.push(claim(w, w, at), u64::MAX), me);
        assert_eq!(p.total, QUEUE);
        assert_eq!(p.by_worker[&WorkerId(1)].len(), PER_WORKER - 1);
        assert_eq!(p.by_worker[&WorkerId(w)].len(), 1);
        // Taken in turn, each worker's first in order.
        let first = p.take(|_| true, |_| true).unwrap();
        assert_eq!((first.0.worker, first.1), (WorkerId(1), 5));
        assert_eq!(p.take(|_| true, |_| true).unwrap().0.worker, WorkerId(2));
        assert_eq!(p.total, QUEUE - 2);
    }

    /// Picks never tried go before those put back, which are the first to
    /// be dropped; a pick that waits already isn't queued twice.
    #[test]
    fn a_pick_never_tried_goes_first() {
        let (_offers, queue) = channel();
        let mut p = lock(&queue.shared.pending);
        let at = Instant::now();
        let mut tried = claim(1, 1, at);
        tried.tries = 1;
        assert_eq!(p.push(tried.clone(), 1), None);
        let mut again = tried;
        again.tries = 0;
        assert_eq!(p.push(again, 1), None);
        assert_eq!(p.total, 1);
        assert_eq!(p.push(claim(1, 2, at), 2), None);
        for i in 3..=PER_WORKER as u32 {
            assert_eq!(p.push(claim(1, i, at), u64::from(i)), None);
        }
        let tries =
            |p: &Pending| -> u32 { p.by_worker[&WorkerId(1)].values().map(|c| c.tries).sum() };
        assert_eq!((p.total, tries(&p)), (PER_WORKER, 1));
        assert_eq!(p.push(claim(1, 9_999, at), 9_999), Some(WorkerId(1)));
        assert_eq!((p.total, tries(&p)), (PER_WORKER, 0));
        assert_eq!(p.take(|_| true, |_| true).unwrap().1, 2);
    }

    fn facts(raw: &[u8]) -> StoredFacts {
        let store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let info = Info::parse(raw).unwrap();
        StoredFacts::of(&store.preparer().prepare(&info, None).unwrap(), &info)
    }

    type Change = fn(&mut StoredFacts, TextEncoding);

    /// Only bytes and numbers are a worker's fault: another reading of the
    /// same bytes, as another app version may give, never is.
    #[test]
    fn only_bytes_and_numbers_are_a_workers_fault() {
        let raw = dict(2, 1, 1, 4, 20);
        let own = facts(&raw);
        assert_eq!(differs(&own, &own, &raw), None);
        let gbk = TextEncoding::for_label(b"gbk").unwrap();
        let readings: [Change; 5] = [
            |f, _| f.legacy_enc = None,
            |f, e| f.legacy_enc = Some(e.id()),
            |f, e| f.files.encoding = e,
            |f, e| f.name_raw = Some((f.name.clone().into_bytes(), e.id())),
            |f, _| f.flags ^= flags::WARNINGS | flags::PADDING | flags::SYMLINKS,
        ];
        for (i, change) in readings.into_iter().enumerate() {
            let mut row = own.clone();
            change(&mut row, gbk);
            assert_ne!(row, own, "{i}");
            assert_eq!(differs(&row, &own, &raw), None, "{i}");
        }
        let faults: [(Change, Mismatch); 15] = [
            (|f, _| f.flags ^= flags::PRIVATE, Mismatch::Private),
            (|f, _| f.name.push('x'), Mismatch::Name),
            (
                |f, _| f.name.push(char::REPLACEMENT_CHARACTER),
                Mismatch::Name,
            ),
            (
                |f, _| f.name = char::REPLACEMENT_CHARACTER.into(),
                Mismatch::Name,
            ),
            (|f, _| f.size += 1, Mismatch::Size),
            (|f, _| f.file_count += 1, Mismatch::Size),
            (
                |f, _| {
                    f.files.files[1].attrs.insert(FileAttrs::PADDING);
                    f.size -= f.files.files[1].size;
                    f.file_count -= 1;
                },
                Mismatch::Size,
            ),
            (|f, _| f.files.files[1].size += 1, Mismatch::Files),
            (|f, _| f.files.files[1].path[0].push(b'x'), Mismatch::Files),
            (
                |f, _| f.files.files[1].path.push(b"x".into()),
                Mismatch::Files,
            ),
            (|f, _| f.files.files.truncate(1), Mismatch::Files),
            (|f, _| f.piece_len += 1, Mismatch::Pieces),
            (|f, _| f.info_size += 1, Mismatch::Pieces),
            (|f, _| f.hashes.v2 = Some([1; 32]), Mismatch::Pieces),
            (|f, _| f.flags ^= flags::SINGLE_FILE, Mismatch::Flags),
        ];
        for (i, (change, want)) in faults.into_iter().enumerate() {
            let mut row = own.clone();
            change(&mut row, gbk);
            assert_eq!(differs(&row, &own, &raw), Some(want), "{i}");
        }
    }

    /// Padding marks may differ where the dict gives cause for one, with the
    /// size and the file count that follow; nowhere else, and never alone.
    #[test]
    fn padding_marks_differ_only_where_the_dict_gives_cause() {
        let info = |file: &[u8]| {
            let mut d = b"d5:filesld6:lengthi5e4:pathl1:aeed6:lengthi7e".to_vec();
            d.extend(file);
            d.extend(b"ee4:name1:n12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae");
            d
        };
        let turned = |own: &StoredFacts| {
            let mut row = own.clone();
            let f = &mut row.files.files[1];
            if f.is_padding() {
                f.attrs = FileAttrs::empty();
                row.size += 7;
                row.file_count += 1;
            } else {
                f.attrs = FileAttrs::PADDING;
                row.size -= 7;
                row.file_count -= 1;
            }
            row
        };
        for (file, cause) in [
            (&b"4:pathl20:_____padding_file_0/e"[..], true),
            (b"4:pathl4:.pad1:7e", true),
            (b"4:pathl1:be", false),
        ] {
            let raw = info(file);
            let own = facts(&raw);
            assert_eq!(own.files.files[1].is_padding(), cause);
            let row = turned(&own);
            let want = (!cause).then_some(Mismatch::Size);
            assert_eq!(differs(&row, &own, &raw), want);
            let mut row = row;
            row.size += 1;
            assert_eq!(differs(&row, &own, &raw), Some(Mismatch::Size));
        }
        let mut said = b"d5:filesld6:lengthi5e4:pathl1:aeed4:attr1:p6:lengthi7eee".to_vec();
        said.extend(b"4:name1:n12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae");
        let own = facts(&said);
        assert_eq!(differs(&turned(&own), &own, &said), None);
        let named = info(b"4:pathl1:be4:attr1:p");
        // Bencode's order: `attr` first.
        let named = String::from_utf8(named).unwrap();
        let named = named.replace(
            "d6:lengthi7e4:pathl1:be4:attr1:p",
            "d4:attr1:p6:lengthi7e4:pathl1:be",
        );
        let by_attr = facts(named.as_bytes());
        assert!(by_attr.files.files[1].is_padding());
        let row = turned(&by_attr);
        assert_eq!(differs(&row, &by_attr, named.as_bytes()), None);
        // It has no path in the dict: any version's name for padding will do.
        let mut row = own.clone();
        for (path, want) in [
            (&b"_____padding_file_1"[..], None),
            (b"other", Some(Mismatch::Files)),
        ] {
            row.files.files[1].path = vec![path.to_vec()];
            assert_eq!(differs(&row, &own, &said), want);
        }
    }

    /// A pure v2 torrent's paths are read from its file tree, in the tree's
    /// own order, whatever this server made of them.
    #[test]
    fn a_v2_rows_paths_may_be_any_reading_of_the_tree() {
        let gbk = TextEncoding::for_label(b"gbk").unwrap();
        let other = TextEncoding::for_label(b"windows-1252").unwrap();
        // "中文" in GBK, and "文字" in UTF-8, in key order.
        let legacy: &[u8] = &[0xd6, 0xd0, 0xce, 0xc4];
        let utf8 = "文字".as_bytes();
        let s = |b: &[u8]| [format!("{}:", b.len()).as_bytes(), b].concat();
        let leaf = |n: u8| {
            let root = [&b"d0:d6:lengthi9e11:pieces root32:"[..], &[n; 32], b"ee"];
            root.concat()
        };
        let raw = [
            &b"d9:file treed"[..],
            &s(legacy),
            &leaf(1),
            // In a folder of its own.
            &s(utf8),
            b"d",
            &s(utf8),
            &leaf(2),
            b"ee12:meta versioni2e4:name1:n12:piece lengthi16384ee",
        ]
        .concat();
        let own = facts(&raw);
        assert_eq!(own.files.files.len(), 2);
        for e in [gbk, other, TextEncoding::UTF8] {
            let mut row = own.clone();
            row.files.encoding = e;
            row.files.files[0].path = vec![legacy.to_vec()];
            row.files.files[1].path = vec![utf8.to_vec(); 2];
            assert_eq!(differs(&row, &own, &raw), None, "{}", e.name());
            row.files.files[1].path = vec![b"other".to_vec()];
            assert_eq!(differs(&row, &own, &raw), Some(Mismatch::Files));
        }
    }

    /// One path in a long list that is no reading decides.
    #[test]
    fn one_path_in_a_long_list_decides() {
        let raw = dict(20_000, 2, 1, 8, 20);
        let own = facts(&raw);
        let mut row = own.clone();
        row.files.files.last_mut().unwrap().path = vec![b"other".to_vec()];
        assert_eq!(differs(&row, &own, &raw), Some(Mismatch::Files));
        // The same text under another label: nothing is left to try.
        let mut row = own.clone();
        row.files.encoding = TextEncoding::for_label(b"windows-1252").unwrap();
        assert_eq!(differs(&row, &own, &raw), None);
    }

    /// Text that isn't UTF-8, with or without its UTF-8 form beside it: a row
    /// may hold either form, read in any one encoding, whole or with losses,
    /// and no other text.
    #[test]
    fn a_row_may_hold_any_reading_of_the_dicts_bytes() {
        // "中文" in GBK, then the same in UTF-8.
        let plain: &[u8] = &[0xd6, 0xd0, 0xce, 0xc4];
        let twin = "中文".as_bytes();
        let with = |k: &[u8], v: &[u8]| {
            let mut d = format!("{}:", k.len()).into_bytes();
            d.extend_from_slice(k);
            d.extend_from_slice(v);
            d
        };
        let s = |b: &[u8]| with(b, b"");
        let info = |twins: bool| {
            let mut d = b"d5:filesl".to_vec();
            d.extend(b"d6:lengthi1e4:pathl");
            d.extend(s(plain));
            d.push(b'e');
            if twins {
                d.extend(b"10:path.utf-8l");
                d.extend(s(twin));
                d.push(b'e');
            }
            d.extend(b"ee4:name");
            d.extend(s(plain));
            if twins {
                d.extend(b"10:name.utf-8");
                d.extend(s(twin));
            }
            d.extend(b"12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae");
            d
        };
        let gbk = TextEncoding::for_label(b"gbk").unwrap();
        let other = TextEncoding::for_label(b"windows-1252").unwrap();
        for twins in [false, true] {
            let raw = info(twins);
            let own = facts(&raw);
            assert_eq!(own.name, "中文", "{twins}");
            let read_in = |e: TextEncoding, bytes: &[u8]| {
                let mut row = own.clone();
                row.name = e.decode(bytes).into_owned();
                row.name_raw = (e != TextEncoding::UTF8).then(|| (bytes.to_vec(), e.id()));
                row.files.encoding = e;
                row.files.files[0].path = vec![bytes.to_vec()];
                row
            };
            let mut rows = vec![
                read_in(gbk, plain),
                read_in(other, plain),
                // With losses, and the bytes not kept.
                read_in(TextEncoding::UTF8, plain),
            ];
            if twins {
                rows.push(read_in(TextEncoding::UTF8, twin));
            }
            for (i, row) in rows.iter().enumerate() {
                assert_eq!(differs(row, &own, &raw), None, "{twins} {i}");
            }
            let no: [(Change, Mismatch); 3] = [
                (|f, _| f.name = "中\u{fffd}".into(), Mismatch::Name),
                (|f, _| f.name = "other".into(), Mismatch::Name),
                (
                    |f, _| f.files.files[0].path = vec![b"\xff\xff".to_vec()],
                    Mismatch::Files,
                ),
            ];
            for (i, (change, want)) in no.into_iter().enumerate() {
                let mut row = own.clone();
                change(&mut row, gbk);
                assert_eq!(differs(&row, &own, &raw), Some(want), "{twins} {i}");
            }
        }
    }

    /// Only bytes no app version reads as an info dict are a worker's fault.
    #[test]
    fn only_what_no_version_reads_is_unreadable() {
        let read = |raw: &[u8]| unreadable(&Info::parse(raw).unwrap_err());
        for raw in [
            &b"no bencode"[..],
            b"d4:name1:ne",
            b"d4:namei1e12:piece lengthi1ee",
            b"d6:lengthi1e4:name1:n",
        ] {
            assert!(read(raw), "{raw:?}");
        }
        let nested = [&b"d1:a"[..], &b"l".repeat(500), &b"e".repeat(501)].concat();
        for raw in [
            &nested[..],
            // A value, not a field, it refuses.
            b"d6:lengthi1e4:name1:n12:piece lengthi0ee",
            b"d12:meta versioni9e4:name1:n12:piece lengthi1ee",
            // Files another version may take without a path or a length.
            b"d5:filesld6:lengthi1eee4:name1:n12:piece lengthi1ee",
            b"d5:filesld4:pathl1:aeee4:name1:n12:piece lengthi1ee",
        ] {
            assert!(!read(raw), "{raw:?}");
        }
    }

    /// A refetched dict the coordinator can't read within its own limits
    /// or refuses where another version may not, is unverifiable, and one it
    /// has no room for now is read later:
    /// never the worker's fault. One that's no info dict at all is.
    #[test]
    fn the_coordinators_own_limits_never_fail_a_worker() {
        let store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let mut preparer = store.preparer();
        let mut judged = |raw: &[u8], parses: &Parses| {
            let key = InfoHash({
                use sha1::Digest as _;
                sha1::Sha1::digest(raw).into()
            });
            let stored = StoredHashes {
                primary: key.0,
                v2: None,
            };
            judge(&mut preparer, parses, &key, &stored, raw)
        };
        let many = dict(20_000, 4, 1, 8, 20);
        let small = Parses::within(16 << 20, 4 << 20);
        assert!(matches!(judged(&many, &small), Found::Skip));
        let busy = Parses::main(16 << 20).with_wait(Duration::from_millis(20));
        let whole = busy
            .pool()
            .take(busy.pool().capacity(), std::time::Instant::now())
            .unwrap();
        assert!(matches!(judged(&dict(1, 1, 1, 4, 20), &busy), Found::Busy));
        drop(whole);
        assert!(matches!(
            judged(&dict(1, 1, 1, 4, 20), &busy),
            Found::Own(_)
        ));
        for none in [&b"d4:name1:ne"[..], b"d4:namei1ee", b"no bencode"] {
            assert!(matches!(
                judged(none, &busy),
                Found::Differs(Mismatch::Invalid)
            ));
        }
        // A piece length of 0: refused here for its value.
        assert!(matches!(
            judged(
                b"d6:lengthi1e4:name1:n12:piece lengthi0e6:pieces20:aaaaaaaaaaaaaaaaaaaae",
                &busy
            ),
            Found::Skip
        ));
    }

    /// What a worker said of a key while its check ran goes with the pick
    /// when it's put back: it's known for as long as the pick waits.
    #[test]
    fn a_pick_put_back_keeps_what_is_known_of_it() {
        let (offers, _queue) = channel();
        let mut p = lock(&offers.shared.pending);
        let now = Instant::now();
        for (i, twice) in [(1, true), (2, false)] {
            let c = claim(7, i, now);
            assert_eq!(p.decide(&c, [1; 16], 0), Copy::First);
            if twice {
                assert_eq!(p.decide(&c, [2; 16], 0), Copy::Other);
            }
            assert_eq!(p.put_back(c, 0), None);
            p.seen.clear();
            let (c, _) = p.take(|_| true, |_| true).unwrap();
            assert_eq!((c.tries, p.contradicted(&c)), (1, twice));
        }
    }

    /// A pick is remembered until a lease TTL after its last copy, and at
    /// most [`REMEMBER_MOST`] of a worker's: the one highest in the
    /// sampler's order goes first.
    #[test]
    fn what_was_decided_is_remembered_within_bounds() {
        let (offers, _queue) = channel();
        let start = Instant::now();
        let claim = |i: u32, at: Instant| claim(7, i, at);
        let mut p = lock(&offers.shared.pending);
        let most = REMEMBER_MOST as u32;
        for i in 0..most {
            assert_eq!(
                p.decide(&claim(i, start), [1; 16], u64::from(i)),
                Copy::First
            );
        }
        assert_eq!(p.decide(&claim(0, start), [1; 16], 0), Copy::Same);
        assert_eq!(p.decide(&claim(0, start), [2; 16], 0), Copy::Other);
        assert!(p.contradicted(&claim(0, start)));
        // Another lease of the key is another pick.
        let mut again = claim(0, start);
        again.token = Token(2);
        assert_eq!(p.decide(&again, [2; 16], 0), Copy::First);
        assert_eq!(p.seen[&WorkerId(7)].len(), REMEMBER_MOST);
        assert!(!p.seen[&WorkerId(7)].contains_key(&(claim(most - 1, start).key, Token(1))));
        // Past the TTL, all that's left is what came since.
        let later = start + REMEMBER + Duration::from_secs(1);
        assert_eq!(p.decide(&claim(5, later), [1; 16], 5), Copy::First);
        assert_eq!(p.decide(&claim(most, later), [1; 16], 9), Copy::First);
        assert_eq!(p.seen[&WorkerId(7)].len(), 2);
    }
}
