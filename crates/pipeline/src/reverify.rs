//! Re-verification of remote workers' results (WK-13b; architecture §19.4
//! "trust but verify"; `docs/decisions/2026-11-30-WK-13b.md`).
//!
//! A remote worker's record is stored on its word: every privacy gate
//! treats the row as private until this node has checked it
//! (`flags::REMOTE_UNVERIFIED`, WK-9). About one result in
//! [`ONE_IN`] is checked here:
//!
//! - **Sample.** [`Sampler`] picks a result by a keyed hash of its key. The
//!   key is new at every start, from the system's random source, and never
//!   leaves the process (no setting, export, log, event or metric holds
//!   it), so a worker can't tell which of its results are checked.
//! - **Offer.** The remote intake offers each picked result ([`Offers`]) to
//!   a small queue; a full queue drops it and counts it. A result the
//!   worker marked private (BEP 27), or that only private sources reported
//!   by the coordinator's own record, is never checked: its key must never
//!   reach a public peer finder (§18.7). It's counted, and the intake also
//!   counts each worker's private claims in Insights.
//! - **Check.** [`Reverifier`] waits for the writer to commit the result,
//!   then checks that the stored row is still unverified, still that
//!   worker's and not private ([`RemoteRow::Pending`]), and that the
//!   content-safety floor refuses none of its hashes ([`Floor`]; a refused
//!   key is never fetched and counts as unverifiable). It fetches the info
//!   dict with the coordinator's own fetcher ([`Refetch`], peers from its
//!   own peer finders, the fetch options' size cap and timeouts), and
//!   derives the same facts the worker's record gave ([`Facts`]).
//! - **Verdict.** Every fact matches: the bit is cleared on that one row
//!   ([`Store::clear_remote_unverified`]), the only path that clears it.
//!   A fact differs: that worker is quarantined ([`Verdicts`]); nothing
//!   else changes. No dict (no peers, a refused or oversize fetch, a dict
//!   that doesn't hash to the key, the coordinator's own failure to
//!   prepare it): unverifiable, counted, the row unchanged, never a
//!   verdict.
//! - **Stop.** When the cluster server or the pipeline closes, the intake
//!   stops the checks ([`Offers::stop`]): a wait or fetch under way ends,
//!   and the rest of the queue is dropped.
//!
//! The coordinator's lookup of a sampled key is the one public lookup of a
//! `REMOTE_UNVERIFIED` key: a key a public source reported, which the
//! worker didn't mark private, is no secret (decisions file).

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use lodestar_classify::FileInfo;
use lodestar_cluster::WorkerId;
use lodestar_metainfo::InfoHash;
use lodestar_sources::{BoxFuture, Fetcher, PeerRequest};

use crate::parse::{Parses, Refused, STORED_LIMITS};
use lodestar_store::workers::RemoteRow;
use lodestar_store::{Prepared, Preparer, Store, flags};
use siphasher::sip::SipHasher13;
use siphasher::sip128::{Hasher128, SipHasher13 as SipHasher13x128};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, timeout_at};

/// One result in this many is checked: 0.5% (§19.4).
pub const ONE_IN: u64 = 200;

/// Picked results waiting for their check, at most. Checks run one at a
/// time; a busy fleet's picks beyond this are dropped and counted.
pub const QUEUE: usize = 32;

/// How long after its offer a result is checked: the writer commits well
/// within it, so the row it wrote is there to check.
pub const SETTLE: Duration = Duration::from_secs(60);

/// How long the peer finders get to answer a check's lookup.
pub const LOOKUP_WAIT: Duration = Duration::from_secs(60);

/// Peers a check tries, one after another, each under the fetch options'
/// own timeouts and size cap.
pub const PEERS: usize = 8;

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

    /// A keyed digest of a file list, for [`Facts`]: without the key, a
    /// worker can't make a different list with the same digest.
    fn files_digest(&self, files: &[FileInfo]) -> [u8; 16] {
        use std::hash::Hasher;
        let mut h = SipHasher13x128::new_with_key(&self.key);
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

/// What a check compares: everything a worker's record says of the info
/// dict that the coordinator stores or judges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// The dict-derived flags, BEP 27's `PRIVATE` among them
    /// (`REMOTE_UNVERIFIED` left out).
    flags: i64,
    name: String,
    name_raw: Option<(Vec<u8>, u8)>,
    size: u64,
    file_count: u64,
    piece_len: u64,
    piece_count: u64,
    info_size: u64,
    v2: Option<[u8; 32]>,
    files: [u8; 16],
}

impl Facts {
    /// The facts of a prepared torrent and its file list.
    pub fn of(p: &Prepared, files: &[FileInfo], sampler: &Sampler) -> Facts {
        Facts {
            flags: p.flags & !flags::REMOTE_UNVERIFIED,
            name: p.name.clone(),
            name_raw: p.name_raw.clone(),
            size: p.size,
            file_count: p.file_count,
            piece_len: p.piece_len,
            piece_count: p.piece_count,
            info_size: p.info_size,
            v2: p.info_hash_v2.map(|h| h.0),
            files: sampler.files_digest(files),
        }
    }

    /// The first fact that differs from `own` (the coordinator's), in the
    /// order an admin would look: privacy first.
    pub fn mismatch(&self, own: &Facts) -> Option<Mismatch> {
        if (self.flags ^ own.flags) & flags::PRIVATE != 0 {
            Some(Mismatch::Private)
        } else if self.name != own.name || self.name_raw != own.name_raw {
            Some(Mismatch::Name)
        } else if (self.size, self.file_count) != (own.size, own.file_count) {
            Some(Mismatch::Size)
        } else if self.files != own.files {
            Some(Mismatch::Files)
        } else if (self.piece_len, self.piece_count, self.info_size, self.v2)
            != (own.piece_len, own.piece_count, own.info_size, own.v2)
        {
            Some(Mismatch::Pieces)
        } else if self.flags != own.flags {
            Some(Mismatch::Flags)
        } else {
            None
        }
    }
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
    /// Its piece length or count, its info dict's size, or a hybrid's v2
    /// hash.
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
    pub key: InfoHash,
    pub worker: WorkerId,
    pub facts: Facts,
    /// When it was offered.
    pub at: Instant,
}

/// What re-verification did, for tests and diagnostics.
#[derive(Debug, Default)]
pub struct ReverifyStats {
    /// Results the sampler picked.
    pub sampled: AtomicU64,
    /// Picked results never checked because they're private (the worker's
    /// claim, the coordinator's own record of private-only sources, or the
    /// stored row's flags).
    pub skipped_private: AtomicU64,
    /// Picked results dropped because the queue was full.
    pub dropped: AtomicU64,
    /// Checked results whose row was gone, verified already or another
    /// worker's by the time of the check.
    pub gone: AtomicU64,
    /// Checks that got no dict, or one that doesn't hash to the key.
    pub unverifiable: AtomicU64,
    /// Checks where every fact matched, and the bit was cleared.
    pub passed: AtomicU64,
    /// Checks where a fact differed.
    pub failed: AtomicU64,
    /// Checks that couldn't read or write the store.
    pub store_errors: AtomicU64,
}

fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

/// The remote intake's side: picks results and queues them for their
/// check.
#[derive(Debug)]
pub struct Offers {
    sampler: Arc<Sampler>,
    queue: mpsc::Sender<Claim>,
    stop: watch::Sender<bool>,
    stats: Arc<ReverifyStats>,
}

/// The checking side of [`Offers::channel`], for [`Reverifier::run`].
#[derive(Debug)]
pub struct Queue {
    rx: mpsc::Receiver<Claim>,
    stop: watch::Receiver<bool>,
}

impl Queue {
    /// The next queued claim, without waiting.
    pub fn try_recv(&mut self) -> Result<Claim, mpsc::error::TryRecvError> {
        self.rx.try_recv()
    }
}

impl Offers {
    /// Offers and the queue's checking end, for [`Reverifier::run`].
    pub fn channel(sampler: Arc<Sampler>, stats: Arc<ReverifyStats>) -> (Offers, Queue) {
        let (queue, rx) = mpsc::channel(QUEUE);
        let (stop, stopped) = watch::channel(false);
        (
            Offers {
                sampler,
                queue,
                stop,
                stats,
            },
            Queue { rx, stop: stopped },
        )
    }

    /// Stops the checks now: the one waiting or fetching ends, and the
    /// rest of the queue is dropped (the server or the pipeline closed).
    /// Dropping every `Offers` without this lets the queue drain.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    /// Offers one result handed to the writer: `worker`'s record of `key`,
    /// prepared as `torrent` with `files`. `private_source`: only private
    /// sources reported the key, by the coordinator's own record.
    pub fn offer(
        &self,
        key: InfoHash,
        worker: WorkerId,
        torrent: &Prepared,
        files: &[FileInfo],
        private_source: bool,
    ) {
        if !self.sampler.picks(&key) {
            return;
        }
        bump(&self.stats.sampled);
        if private_source || torrent.flags & (flags::PRIVATE | flags::PRIVATE_SOURCE) != 0 {
            bump(&self.stats.skipped_private);
            return;
        }
        let claim = Claim {
            key,
            worker,
            facts: Facts::of(torrent, files, &self.sampler),
            at: Instant::now(),
        };
        if self.queue.try_send(claim).is_err() {
            bump(&self.stats.dropped);
        }
    }
}

/// Fetches a key's info dict for a check, with the coordinator's own
/// fetcher. `None` when it gets none.
pub trait Refetch: Send + Sync + 'static {
    fn refetch(&self, key: InfoHash) -> BoxFuture<'static, Option<Vec<u8>>>;
}

/// The production [`Refetch`]: peers from the coordinator's own peer
/// finders (one lookup each, no permit, as the pool's lookups without
/// coordinated admission), then the pool's own fetcher on up to
/// [`PEERS`] of them, one at a time. The fetcher keeps its options: the
/// metadata size cap, the timeouts, the network policy's address checks
/// and the interface binding.
pub struct PoolRefetch {
    pub fetcher: Arc<dyn Fetcher>,
    pub finders: Vec<mpsc::Sender<PeerRequest>>,
    pub lookup_wait: Duration,
    pub peers: usize,
}

impl std::fmt::Debug for PoolRefetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PoolRefetch")
            .field("finders", &self.finders.len())
            .finish_non_exhaustive()
    }
}

impl Refetch for PoolRefetch {
    fn refetch(&self, key: InfoHash) -> BoxFuture<'static, Option<Vec<u8>>> {
        let (fetcher, finders) = (self.fetcher.clone(), self.finders.clone());
        let (wait, most) = (self.lookup_wait, self.peers);
        Box::pin(async move {
            let deadline = Instant::now() + wait;
            let mut admits = Vec::new();
            for finder in &finders {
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
            let mut peers: Vec<SocketAddr> = Vec::new();
            for admit in admits {
                if let Ok(Ok(Some(answer))) = timeout_at(deadline, admit).await
                    && let Ok(Ok(found)) = timeout_at(deadline, answer).await
                {
                    peers.extend(found);
                }
            }
            let mut seen = std::collections::HashSet::new();
            peers.retain(|p| seen.insert(*p) && fetcher.allows(*p));
            for peer in peers.into_iter().take(most) {
                if let Ok(f) = fetcher.fetch(peer, key).await {
                    return Some(f.info);
                }
            }
            None
        })
    }
}

/// The content-safety floor's refusal of a key's hashes (the floor's hash
/// list, a subscribed list that drops, a held hash): a refused key is
/// never fetched, and counts as unverifiable.
pub type Floor = Arc<dyn Fn(&[[u8; 20]]) -> bool + Send + Sync>;

/// Where a failed check's verdict goes: that worker, and only it, is
/// quarantined.
pub trait Verdicts: Send + Sync + 'static {
    fn failed(&self, worker: WorkerId, mismatch: Mismatch) -> BoxFuture<'static, ()>;
}

/// Checks the offered results, one at a time, until every [`Offers`] is
/// dropped (the queue drains) or one is stopped ([`Offers::stop`]).
pub struct Reverifier {
    /// The node's parse pool; a refetched dict is parsed within it under
    /// [`STORED_LIMITS`](crate::parse::STORED_LIMITS).
    pub parses: Parses,
    pub sampler: Arc<Sampler>,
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
    /// Leave the row as it is (counted already).
    Skip,
    Matched,
    Differs(Mismatch),
}

impl Reverifier {
    pub async fn run(self, queue: Queue) {
        let Queue { mut rx, stop } = queue;
        let mut checks = Checks {
            parses: self.parses,
            store: Some(self.store),
            sampler: self.sampler,
            refetch: self.refetch,
            verdicts: self.verdicts,
            floor: self.floor,
            stats: self.stats,
            stop,
        };
        loop {
            let mut stop = checks.stop.clone();
            let claim = tokio::select! {
                biased;
                () = stopped(&mut stop) => return,
                claim = rx.recv() => match claim {
                    Some(claim) => claim,
                    None => return,
                },
            };
            tokio::select! {
                biased;
                () = stopped(&mut stop) => return,
                () = tokio::time::sleep_until(claim.at + self.settle) => {}
            }
            checks.check(claim).await;
        }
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

/// [`Reverifier`]'s state while it runs: the store is on a blocking thread
/// during each of its calls.
struct Checks {
    parses: Parses,
    store: Option<Store>,
    sampler: Arc<Sampler>,
    refetch: Arc<dyn Refetch>,
    verdicts: Arc<dyn Verdicts>,
    floor: Floor,
    stats: Arc<ReverifyStats>,
    stop: watch::Receiver<bool>,
}

impl Checks {
    /// `f` on the store, on a blocking thread.
    async fn with_store<T: Send + 'static>(
        &mut self,
        f: impl FnOnce(&mut Store) -> T + Send + 'static,
    ) -> T {
        let mut store = self
            .store
            .take()
            .expect("the store is back after each call");
        let (store, out) = tokio::task::spawn_blocking(move || {
            let out = f(&mut store);
            (store, out)
        })
        .await
        .expect("re-verification store task");
        self.store = Some(store);
        out
    }

    async fn check(&mut self, claim: Claim) {
        let (key, worker) = (claim.key.0, claim.worker.0);
        // The row, and every hash it's stored under (a hybrid's pair, a
        // hold on its partner) for the floor.
        let row = self
            .with_store(move |s| -> Result<_, lodestar_store::Error> {
                let row = s.remote_unverified(&key, worker)?;
                let RemoteRow::Pending(id) = row else {
                    return Ok((row, Vec::new(), false));
                };
                let mut hashes = vec![key];
                let pairs = s.torrent_swarm_hashes(id)?.unwrap_or_default();
                hashes.extend(pairs.into_iter().filter(|h| *h != key));
                let held = s.held_with_partners(&hashes)?;
                Ok((RemoteRow::Pending(id), hashes, held))
            })
            .await;
        match row {
            Ok((RemoteRow::Pending(_), hashes, held)) => {
                if held || (self.floor)(&hashes) {
                    return bump(&self.stats.unverifiable);
                }
            }
            Ok((RemoteRow::Private, ..)) => return bump(&self.stats.skipped_private),
            Ok(_) => return bump(&self.stats.gone),
            Err(_) => return bump(&self.stats.store_errors),
        }
        // The network part ends at a stop; the store's and a verdict's
        // never start half-way.
        let mut stop = self.stop.clone();
        let raw = tokio::select! {
            biased;
            () = stopped(&mut stop) => return,
            raw = self.refetch.refetch(claim.key) => raw,
        };
        let Some(raw) = raw else {
            return bump(&self.stats.unverifiable);
        };
        let sampler = self.sampler.clone();
        let parses = self.parses.clone();
        let theirs = claim.facts;
        let found = self
            .with_store(move |s| {
                let mut preparer = s.preparer();
                judge(&mut preparer, &parses, &sampler, &claim.key, &raw, &theirs)
            })
            .await;
        match found {
            Found::Skip => bump(&self.stats.unverifiable),
            Found::Differs(m) => {
                bump(&self.stats.failed);
                self.verdicts.failed(claim.worker, m).await;
            }
            Found::Matched => {
                match self
                    .with_store(move |s| s.clear_remote_unverified(&key, worker))
                    .await
                {
                    Ok(RemoteRow::Pending(_)) => bump(&self.stats.passed),
                    Ok(RemoteRow::Private) => bump(&self.stats.skipped_private),
                    Ok(_) => bump(&self.stats.gone),
                    Err(_) => bump(&self.stats.store_errors),
                }
            }
        }
    }
}

/// Compares the coordinator's own facts of `raw` with the worker's.
fn judge(
    preparer: &mut Preparer,
    parses: &Parses,
    sampler: &Sampler,
    key: &InfoHash,
    raw: &[u8],
    theirs: &Facts,
) -> Found {
    // Only bytes that hash to the key say anything about the worker's
    // record. The fetcher checks it too; this doesn't rely on any
    // [`Refetch`] having done so.
    if !hashes_to(raw, key) {
        return Found::Skip;
    }
    // A stored dict's limits: whatever the worker could store, this reads.
    let (info, _held) = match parses.info_with(raw, &STORED_LIMITS) {
        Ok(parsed) => parsed,
        // What does hash to the key but isn't metainfo can't be what the
        // worker's record described.
        Err(Refused::Invalid) => return Found::Differs(Mismatch::Invalid),
        // The coordinator's own limits or room, not the worker's:
        // unverifiable, never a fail.
        Err(Refused::Oversize | Refused::Busy) => return Found::Skip,
    };
    if info.primary_hash() != *key {
        // A hybrid found by its v2 key: stored under its v1 hash, which
        // the row lookup already counted as gone.
        return Found::Skip;
    }
    // A failure here is the coordinator's own (compressing the file list,
    // its limits), not the worker's: unverifiable, never a fail.
    let Ok(own) = preparer.prepare(&info, Some(raw)) else {
        return Found::Skip;
    };
    let files = crate::enrich::file_infos(
        &info.files,
        info.path_encoding,
        lodestar_classify::payload::Layout::of(&info),
    );
    match theirs.mismatch(&Facts::of(&own, &files, sampler)) {
        Some(m) => Found::Differs(m),
        None => Found::Matched,
    }
}

/// Whether `raw` hashes to `key`: its SHA-1 (a v1 or hybrid key) or its
/// truncated SHA-256 (a pure v2 key).
fn hashes_to(raw: &[u8], key: &InfoHash) -> bool {
    use sha1::Digest as _;
    let v1: [u8; 20] = sha1::Sha1::digest(raw).into();
    v1 == key.0 || sha2::Sha256::digest(raw)[..20] == key.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::tests::dict;

    /// A refetched dict the coordinator can't read within its own limits
    /// or room is unverifiable, never the worker's fault; one that isn't
    /// metainfo is.
    #[test]
    fn the_coordinators_own_limits_never_fail_a_worker() {
        let store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let mut preparer = store.preparer();
        let sampler = Sampler::new([7; 16], 1);
        let judged = |raw: &[u8], parses: &Parses, preparer: &mut Preparer| {
            let key = InfoHash({
                use sha1::Digest as _;
                sha1::Sha1::digest(raw).into()
            });
            let info = lodestar_metainfo::Info::parse(&dict(1, 1, 1, 4, 20)).unwrap();
            let own = preparer.prepare(&info, None).unwrap();
            let theirs = Facts::of(&own, &[], &sampler);
            judge(preparer, parses, &sampler, &key, raw, &theirs)
        };
        let many = dict(20_000, 4, 1, 8, 20);
        let small = Parses::within(16 << 20, 4 << 20);
        assert!(matches!(judged(&many, &small, &mut preparer), Found::Skip));
        let busy = Parses::main(16 << 20).with_wait(Duration::from_millis(20));
        let _whole = busy
            .pool()
            .take(busy.pool().capacity(), std::time::Instant::now())
            .unwrap();
        assert!(matches!(
            judged(&dict(1, 1, 1, 4, 20), &busy, &mut preparer),
            Found::Skip
        ));
        assert!(matches!(
            judged(b"d4:name1:ne", &Parses::main(16 << 20), &mut preparer),
            Found::Differs(Mismatch::Invalid)
        ));
    }
}
