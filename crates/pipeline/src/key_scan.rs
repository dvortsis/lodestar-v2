//! Finds the claims on stored torrents whose file list a new payload key
//! (CS-8a) matches, and has the writer judge them at once.
//!
//! A key can come from a report, a confirmation or a list. Each addition
//! raises the core's epoch, so the writer needn't know which it was: a
//! change to the core that the claims weren't looked through since starts
//! a scan for every key. A scan only computes signatures; a claim that
//! matches is judged as the ordinary sweep judges it
//! ([`unverified::refile_step`]). Once the store's table of signatures is
//! filled, it says which torrents have one, and only theirs are read. That
//! sweep still goes through every claim under a new engine and after a
//! start, so a scan that an error or a restart cuts short leaves nothing
//! unjudged.

use std::collections::{BTreeSet, HashSet};
use std::time::{Duration, Instant};

use lodestar_filter::{Engine, Handle};
use lodestar_store::claims::Claims;
use lodestar_store::{Error, SourceId, Store};

use crate::unix_now;
use crate::unverified::{self, Phase};
use crate::writer::{Backoff, pass_unreadable};

/// Claims a step reads, and how many of them one thread takes at least.
const PAGE: usize = lodestar_store::unverified::MAX_PAGE;
const SHARE: usize = PAGE / THREADS;
/// Threads a step computes signatures on.
const THREADS: usize = 4;
/// Torrents the table of signatures may answer with: past it, every claim
/// is read.
const MAX_FOUND: usize = 1_000_000;
/// Keys looked up in the table between two looks at the time: few, as each
/// can take a hard disk a read or two.
const KEYS: usize = 8;

#[derive(Debug, Default)]
pub(crate) struct KeyScan {
    /// Nothing is left to look for under `version`.
    pub done: bool,
    /// The engine version it last looked at.
    version: Option<u64>,
    /// The core epoch the claims were looked through at. At a start it's
    /// the engine's: the ordinary sweep then judges all claims.
    covered: Option<i64>,
    /// The scan under way. A key added while it runs waits for the next,
    /// which takes every key there is by then.
    scan: Option<Scan>,
    /// The wait after a store error.
    pub backoff: Backoff,
    /// Fewer claims a step than usual, fewer keys looked up at a time, and
    /// less time for both and for its matches, in tests.
    pub page: Option<usize>,
    pub keys: Option<usize>,
    pub time: Option<Duration>,
}

#[derive(Debug)]
struct Scan {
    /// The core epoch of the engine whose keys these are.
    epoch: i64,
    keys: HashSet<u64>,
    /// The last `(torrent_id, source)` looked at.
    after: (i64, u8),
    /// A page held something that won't read: how many claims are still to
    /// be read one at a time, to find it.
    single: usize,
    /// The keys the store's table of signatures is still to be asked for,
    /// and the torrents it answered with.
    asks: Option<(Vec<u64>, BTreeSet<i64>)>,
    /// The torrents with a claim that matches, when the store's table of
    /// signatures had them all: theirs are judged, and no page is read.
    found: Option<std::vec::IntoIter<i64>>,
}

impl Scan {
    /// Asks the table for the next `some` keys. A claim written meanwhile
    /// is judged as it comes in, so an answer from an earlier step stands.
    /// Every claim is read instead when the table isn't filled, or answers
    /// with too many.
    fn ask(&mut self, store: &Store, some: usize) -> Result<(), Error> {
        let Some((mut left, mut ids)) = self.asks.take() else {
            return Ok(());
        };
        let from = left.len().saturating_sub(some);
        match store.torrents_claimed_with(&left[from..], MAX_FOUND) {
            Ok(None) => return Ok(()),
            Ok(Some(found)) => {
                ids.extend(found);
                left.truncate(from);
            }
            // The same ones at the next try.
            Err(e) => {
                self.asks = Some((left, ids));
                return Err(e);
            }
        }
        if ids.len() >= MAX_FOUND {
            return Ok(());
        }
        if left.is_empty() {
            self.found = Some(ids.into_iter().collect::<Vec<_>>().into_iter());
        } else {
            self.asks = Some((left, ids));
        }
        Ok(())
    }
}

impl KeyScan {
    /// Has a step to take now.
    pub fn ready(&self) -> bool {
        !self.done && self.backoff.ready()
    }

    /// The writer sees `engine`: it looks again when that's a new one.
    pub fn note(&mut self, engine: &Engine) {
        self.covered.get_or_insert(engine.core_epoch);
        if self.version != Some(engine.version) {
            self.version = Some(engine.version);
            self.done = false;
        }
    }
}

/// Whether the file list `c` claims has one of `keys`, as the core reads
/// it: its signature, or the one its padding flags alone give.
fn has_key(c: &Claims, keys: &HashSet<u64>) -> bool {
    let files = unverified::claimed_files(c);
    [
        lodestar_filter::payload_sig(&files),
        lodestar_filter::payload_sig_by_flags(&files),
    ]
    .into_iter()
    .flatten()
    .any(|p| keys.contains(&p.sig))
}

/// Which of `page` the writer judges: those with one of `keys`, and those
/// that don't decode, which can't be judged and so can't be kept.
fn matches(page: &[lodestar_store::unverified::ClaimsBlob], keys: &HashSet<u64>) -> Vec<usize> {
    let of = |first: usize, share: &[lodestar_store::unverified::ClaimsBlob]| -> Vec<usize> {
        // One whose signature can't be computed is judged.
        let hit = |b: &lodestar_store::unverified::ClaimsBlob| {
            crate::caught::unwound(|| {
                lodestar_store::claims::decode(&b.data).map_or(true, |c| has_key(&c, keys))
            })
            .unwrap_or(true)
        };
        let hits = share.iter().enumerate().filter(|(_, b)| hit(b));
        hits.map(|(i, _)| first + i).collect()
    };
    let share = page.len().div_ceil(THREADS).max(SHARE);
    if page.len() <= share {
        return of(0, page);
    }
    std::thread::scope(|s| {
        let shares: Vec<_> = page
            .chunks(share)
            .enumerate()
            .map(|(n, part)| s.spawn(move || of(n * share, part)))
            .collect();
        shares
            .into_iter()
            .flat_map(|t| t.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
            .collect()
    })
}

/// One step: a page of claims looked through, and each that matches
/// judged by the live engine. Returns how many claims it removed.
/// Blocking.
pub(crate) fn step(
    store: &mut Store,
    filter: &Handle,
    state: &mut KeyScan,
    ctx: unverified::Ctx<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
) -> Result<usize, Error> {
    let engine = filter.current();
    state.note(&engine);
    let Some(scan) = &mut state.scan else {
        if state.covered >= Some(engine.core_epoch) {
            state.done = true;
            return Ok(0);
        }
        let mut keys: HashSet<u64> = store.cs_sigs()?.into_iter().collect();
        keys.retain(|k| engine.core.cs.has_sig(*k));
        if keys.is_empty() {
            state.covered = Some(engine.core_epoch);
        } else {
            state.scan = Some(Scan {
                epoch: engine.core_epoch,
                asks: Some((keys.iter().copied().collect(), BTreeSet::new())),
                found: None,
                keys,
                after: (0, lodestar_store::MAX_SOURCES - 1),
                single: 0,
            });
        }
        return Ok(0);
    };
    let time = state.time.unwrap_or(crate::core_rejudge::BATCH_TIME);
    let started = Instant::now();
    while scan.asks.is_some() {
        scan.ask(store, state.keys.unwrap_or(KEYS))?;
        if scan.asks.is_some() && started.elapsed() >= time {
            return Ok(0);
        }
    }
    if let Some(found) = &mut scan.found {
        let mut removed = 0;
        while let Some(id) = found.as_slice().first().copied() {
            let judged = unverified::judge_claims_of(store, filter, &engine, id, ctx, mark)?;
            // The rules changed: the same one again, under the new ones.
            let Some(n) = judged else {
                return Ok(removed);
            };
            removed += n;
            found.next();
            if started.elapsed() >= time {
                return Ok(removed);
            }
        }
        state.covered = Some(scan.epoch);
        state.scan = None;
        return Ok(removed);
    }
    let size = if scan.single > 0 {
        1
    } else {
        state.page.unwrap_or(PAGE)
    };
    let source = SourceId::new(scan.after.1).unwrap_or(SourceId::new(0).expect("0"));
    let page = match store.claim_blobs_after((scan.after.0, source), size) {
        Ok(page) => page,
        // Something in the page won't read: it's read one claim at a time,
        // and what can't be is passed, as under the core gate.
        Err(e) if crate::core_rejudge::row_level(&e) => {
            if scan.single == 0 {
                scan.single = size;
                return Ok(0);
            }
            let removed = pass_unreadable(store, scan.after, ctx.reenrich, e)?;
            scan.single = 0;
            return Ok(removed);
        }
        Err(e) => return Err(e),
    };
    let Some(last) = page.last().map(|b| (b.torrent_id, b.source.get())) else {
        state.covered = Some(scan.epoch);
        state.scan = None;
        return Ok(0);
    };
    let mut removed = 0;
    for i in matches(&page, &scan.keys) {
        // From the claim before it, so it's the one read.
        let before = match i.checked_sub(1).map(|i| &page[i]) {
            Some(b) => (b.torrent_id, b.source.get()),
            None => scan.after,
        };
        let judged = unverified::refile_step(
            store,
            filter,
            engine.version,
            Phase::Claims,
            0,
            before,
            unverified::Ctx {
                page: Some(1),
                ..ctx
            },
            unix_now(),
            mark,
        );
        match judged {
            // The rules changed: this page again, under the new ones.
            Ok(step) if step.rejected => return Ok(removed),
            Ok(step) => removed += step.removed,
            Err(e) if crate::core_rejudge::row_level(&e) => {
                removed += pass_unreadable(store, before, ctx.reenrich, e)?;
            }
            Err(e) => return Err(e),
        }
        // Each match is a write of its own: the next step goes on after
        // this one when they take long.
        if started.elapsed() >= time {
            scan.after = (page[i].torrent_id, page[i].source.get());
            scan.single = scan.single.saturating_sub(1);
            return Ok(removed);
        }
    }
    scan.after = last;
    scan.single = scan.single.saturating_sub(1);
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_store::claims::{ClaimedFile, encode};
    use lodestar_store::unverified::ClaimsBlob;

    /// A page split between threads gives every match in it, by its place
    /// there, and what doesn't decode.
    #[test]
    fn a_whole_page_is_looked_through() {
        let claims = |size| Claims {
            name: Some("Garden".into()),
            files: vec![ClaimedFile {
                path: "a.mkv".into(),
                size: Some(size),
            }],
            ..Claims::default()
        };
        let key = |c: &Claims| {
            let files = unverified::claimed_files(c);
            lodestar_filter::payload_sig(&files).unwrap().sig
        };
        let keys = HashSet::from([key(&claims(7 << 30))]);
        for len in [0, 1, SHARE, SHARE + 1, PAGE - 1, PAGE] {
            let hits: Vec<usize> = (0..len).filter(|i| i % 97 == 5 || i + 1 == len).collect();
            let blob = |i: usize| ClaimsBlob {
                torrent_id: i as i64,
                source: SourceId::new(1).unwrap(),
                data: match i {
                    5 => vec![0xff; 9],
                    _ if hits.contains(&i) => encode(&claims(7 << 30), 3).unwrap(),
                    _ => encode(&claims(i as u64 + 1), 3).unwrap(),
                },
            };
            let page: Vec<ClaimsBlob> = (0..len).map(blob).collect();
            assert_eq!(matches(&page, &keys), hits, "{len}");
        }
    }
}
