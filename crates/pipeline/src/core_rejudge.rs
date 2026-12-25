//! The core re-judge (§20.5): once the core changes (its
//! [`CORE_VERSION`] goes up), every stored torrent judged by an older one
//! is judged again by today's, in bounded batches that resume where they
//! stopped. So are torrents stored above the store's high-water id by a
//! build that doesn't keep the marker. It runs in two phases behind the
//! one marker: first the torrents [`rejudge_first`] picks, which the
//! earlier core may have judged differently, then every other. What the
//! core now holds is held as ingest would hold it. A torrent that can't be
//! judged (its row or file list won't read or is bigger than the core
//! reads, or judging it fails) is held as too large to judge, never left
//! shown. Only stored torrents are read: a quarantine row is never judged
//! again from its sealed name here.
//!
//! A batch that mostly won't read (the breaker, [`BREAKER_ROWS`]) holds
//! only what today's core holds among its torrents that did read: its
//! range is kept in the store ([`Stall`]) and the pass goes on past it.
//! Once both phases are done, the kept ranges are judged again, with a
//! wait between tries, and the pass stays unfinished, with the store not
//! marked as judged, until every one has been judged.
//!
//! Known limits: a row an older build rewrote in place while downgraded
//! isn't seen by the high-water id; a batch's totals are written after
//! its holds commit, so a restart between the two undercounts that batch
//! (its held torrents are gone, so they aren't counted again).

use std::time::{Duration, Instant};

use lodestar_classify::{ContentType, FileInfo, file_infos};
use lodestar_filter::reclassify::{Refiling, Stored, rejudge_core_views};
use lodestar_filter::{CORE_VERSION, Decision, Engine, Handle, Item, MAX_FILES, rejudge_first};
use lodestar_store::{CorePass, Error, FilesBound, Store, TorrentRow};

use crate::enrich::Backfill;
use crate::readings::Other;

mod parallel;
pub use parallel::{
    CHUNK, IdSource, LOST, MAX_READERS, Prefetch, READ_SLICE, READER_KEY, Setup, SharedJudge,
    YieldHook, clear_record,
};
pub(crate) use parallel::{READ_ROWS, begin_read, end_read};

/// How long one batch may hold the store: the writer's other work waits
/// meanwhile. The batch stops after the torrent that passes it.
pub const BATCH_TIME: Duration = Duration::from_millis(250);

/// The biggest stored file list the re-judge reads: past it, the torrent
/// is held as too large to judge without decoding the list. Files as the
/// core reads them, and metainfo's own totals for path bytes and
/// segments.
pub const FILES_BOUND: FilesBound = FilesBound {
    files: MAX_FILES,
    path_bytes: 32 << 20,
    segments: 2_000_000,
    raw_bytes: 64 << 20,
};

/// A batch in which more than half the torrents, and more than this many,
/// won't read stops instead of holding them: that's the store failing
/// (a damaged dictionary, a damaged page), not the torrents. Its range is
/// kept ([`Stall`]) and the pass moves past it.
pub const BREAKER_ROWS: usize = 16;

/// What [`rejudge_stored`] fails with when the breaker stops a stalled
/// range judged again ([`RETRY_PHASE`]): the caller waits before the next
/// try.
pub const BREAKER: &str = "too many stored torrents in one batch won't read";

/// One batch of the core re-judge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoreRejudged {
    /// Torrents judged again.
    pub judged: usize,
    /// Torrents left for the other phase.
    pub left: usize,
    /// Swarm hashes of the torrents it held back (dropped or quarantined):
    /// intake must refuse them now.
    pub held: Vec<[u8; 20]>,
    /// The classification rules changed during the batch, so nothing was
    /// written: run it again from the same place.
    pub rejected: bool,
    /// The pass's totals before this batch, and after it.
    pub before: CorePass,
    pub after: CorePass,
    /// The batch ended its phase (`before.phase`).
    pub phase_done: bool,
    /// The pass reached the end: the store is now judged by today's core.
    pub finished: bool,
    /// Both phases are done and only stalled ranges are left: they're
    /// judged again from time to time, and the pass stays unfinished.
    pub waiting: bool,
    /// The breaker stopped this batch, in a range of its own: it's kept to
    /// judge again, and the pass moved past it. `None` when the batch only
    /// extended a kept range (the pass still moved past it).
    pub stall: Option<Stall>,
    /// A stalled range judged through in this batch, and removed.
    pub cleared: Option<Stall>,
    /// The stalled ranges still to judge after this batch.
    pub stalled: Stalled,
    /// The core changed in the store since the engine was loaded: nothing
    /// was judged, and the pass waits for the engine to catch up.
    pub engine_behind: bool,
    /// The readers hadn't judged the batch's rows yet ([`Prefetch`]):
    /// nothing was written, and the pass stands where it was. Neither a
    /// success nor a failure.
    pub waited: bool,
}

/// Marks an empty store as judged by today's core: what this build stores
/// next, it judges (a fresh `lodestar import`, a fresh server).
pub fn seed_if_empty(store: &mut Store) -> Result<(), Error> {
    store.seed_core_marker(CORE_VERSION)
}

/// Records that this build judged every torrent stored now (the store's
/// high-water id), when no re-judge is under way. Only for a caller that
/// knows nothing was due before it stored ([`is_current`]): the writer
/// once its pass is done, an import that started on a current store.
pub fn note_judged(store: &mut Store) -> Result<(), Error> {
    store.advance_core_seen(CORE_VERSION)
}

/// Whether every stored torrent was judged by today's core: no re-judge
/// is due (one judged by an older core, or stored by an older build).
pub fn is_current(store: &mut Store) -> Result<bool, Error> {
    Ok(store.core_rejudge_due(CORE_VERSION)?.is_none())
}

/// Whether a store error is about one torrent's own rows (they won't
/// decode, or are bigger than [`FILES_BOUND`]), so that torrent can't be
/// judged and is held, rather than the store failing (the batch is tried
/// again). A missing compression dictionary is the store's fault.
pub(crate) fn row_level(e: &Error) -> bool {
    use lodestar_store::rusqlite::Error as Sql;
    match e {
        Error::Compression(e) => e.kind() != std::io::ErrorKind::NotFound,
        Error::Codec(_) | Error::Corrupt(_) | Error::Invalid(_) => true,
        Error::Sqlite(e) => matches!(
            e,
            Sql::FromSqlConversionFailure(..)
                | Sql::InvalidColumnType(..)
                | Sql::IntegralValueOutOfRange(..)
                | Sql::Utf8Error(..)
        ),
        _ => false,
    }
}

/// How one stored torrent's judgment turned out.
pub(crate) enum Row {
    /// No longer stored.
    Gone,
    /// Judged in the other phase.
    Left,
    /// Judged again: what to apply, if anything, and whether it was held
    /// because it couldn't be judged at all.
    Judged(Option<Refiling>, bool),
}

/// Today's core on one stored torrent, as ingest judges it.
/// Its views (a name and files each, [`Other`]) are judged with it, on its
/// own classification.
pub(crate) type Judge<'a> = dyn Fn(&TorrentRow, &[FileInfo], &Other<'_>, &Stored<'_>, &Engine, i64) -> Option<(Decision, bool)>
    + 'a;

/// Judges again, by today's core, the stored torrents after where the
/// re-judge to [`CORE_VERSION`] stopped, in its phase: up to `limit`, or
/// as many as [`BATCH_TIME`] allows (at least one). Records the place and
/// totals. At the end of the first phase it starts the second; at the end
/// of the second it records the store as judged by today's core. `None`
/// when there's nothing to do (an empty store is marked so first). `mark`
/// is called with the hashes the batch will hold just before its write,
/// as the backfill does. A batch that mostly won't read holds only the
/// core's holds on torrents that did read: its range is kept ([`Stall`])
/// and the pass moves on. Once both phases are done, the kept ranges are
/// judged again ([`RETRY_PHASE`]); one the breaker stops again fails with
/// [`BREAKER`]. The pass finishes only once none is left.
pub fn rejudge_stored(
    store: &mut Store,
    filter: &Handle,
    limit: usize,
    ctx: &Backfill<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
) -> Result<Option<CoreRejudged>, Error> {
    rejudge_with(
        store,
        filter,
        limit,
        ctx,
        mark,
        &rejudge_core_views,
        BATCH_TIME,
    )
}

/// [`rejudge_stored`] with the first two phases read and judged by `pool`'s
/// readers (X-rejudge-parallel, [`Prefetch`]): every write is still made
/// here, in id order, as the serial pass makes it, a batch of `limit` at a
/// time. A batch whose chunk isn't judged yet writes nothing and comes back
/// with the pass where it was; one the pool can't give is judged here.
pub fn rejudge_pooled(
    store: &mut Store,
    filter: &Handle,
    limit: usize,
    ctx: &Backfill<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
    pool: &mut Prefetch,
) -> Result<Option<CoreRejudged>, Error> {
    rejudge_in(
        store,
        filter,
        limit,
        ctx,
        mark,
        &rejudge_core_views,
        BATCH_TIME,
        Some((pool, parallel::WAIT)),
    )
}

/// [`rejudge_stored`] with the judge and the batch's time given: what tests
/// vary. `batch_time` is [`BATCH_TIME`] outside them.
pub(crate) fn rejudge_with(
    store: &mut Store,
    filter: &Handle,
    limit: usize,
    ctx: &Backfill<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
    judge: &Judge<'_>,
    batch_time: Duration,
) -> Result<Option<CoreRejudged>, Error> {
    rejudge_in(store, filter, limit, ctx, mark, judge, batch_time, None)
}

/// [`rejudge_with`], with the pool (and how long a batch waits for its
/// chunk) when the readers judge.
#[allow(
    clippy::too_many_arguments,
    reason = "the batch's inputs, as rejudge_with's"
)]
pub(crate) fn rejudge_in(
    store: &mut Store,
    filter: &Handle,
    limit: usize,
    ctx: &Backfill<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
    judge: &Judge<'_>,
    batch_time: Duration,
    pool: Option<(&mut Prefetch, Duration)>,
) -> Result<Option<CoreRejudged>, Error> {
    let Some(mut before) = store.core_rejudge_due(CORE_VERSION)? else {
        return Ok(None);
    };
    // A pass about to start on an empty store has nothing to judge: mark
    // it instead (only then, not on every batch).
    if before
        == (CorePass {
            epoch: before.epoch,
            ..CorePass::starting(before.start)
        })
    {
        seed_if_empty(store)?;
        match store.core_rejudge_due(CORE_VERSION)? {
            Some(pass) => before = pass,
            None => return Ok(None),
        }
    }
    // A change to the core put this pass due before the engine was
    // reloaded with it: judging now would record the old core's verdicts
    // under the new epoch. Wait for the reload.
    if filter.current().core_epoch < before.epoch {
        return Ok(Some(CoreRejudged {
            before,
            after: before,
            engine_behind: true,
            ..CoreRejudged::default()
        }));
    }
    let stalls = load_stalls(store, before.start)?;
    if before.phase >= RETRY_PHASE {
        return retry_stall(
            store, filter, limit, ctx, mark, judge, batch_time, before, stalls,
        );
    }
    // The generation first, then the rules, as the backfill reads them.
    let generation = store.class_gen()?;
    let engine = filter.current();
    if let Some((pool, wait)) = pool {
        let key = parallel::Key {
            start: before.start,
            epoch: before.epoch,
            phase: before.phase,
        };
        match pool.next(store, key, before.after, &engine, limit, ctx, judge, wait)? {
            parallel::Next::Rows {
                rows,
                generation,
                engine,
            } => {
                let mut b = Batch::from(before.after);
                for (id, row) in rows {
                    b.push(id, row);
                }
                return commit(store, before, generation, &engine, b, stalls, ctx, mark);
            }
            // Nothing written: the pass stands where it was.
            parallel::Next::Wait => {
                return Ok(Some(CoreRejudged {
                    before,
                    after: before,
                    waited: true,
                    stalled: totals(&stalls),
                    ..CoreRejudged::default()
                }));
            }
            parallel::Next::Serial => {}
        }
    }
    let ids = store.ids_after(before.after, limit.max(1))?;
    if ids.is_empty() {
        let next = if before.phase >= 2 {
            // The end of the second phase: done, unless ranges the breaker
            // stopped are still to judge.
            if stalls.is_empty() {
                if !finish(store, before.epoch)? {
                    // The core changed since this pass was read: it starts
                    // again where that change put it.
                    return Ok(Some(CoreRejudged {
                        before,
                        after: before,
                        ..CoreRejudged::default()
                    }));
                }
                return Ok(Some(CoreRejudged {
                    before,
                    after: before,
                    phase_done: true,
                    finished: true,
                    ..CoreRejudged::default()
                }));
            }
            CorePass {
                phase: RETRY_PHASE,
                ..before
            }
        } else {
            // The first phase is done: the second goes over the same ids.
            CorePass {
                phase: 2,
                after: before.start,
                ..before
            }
        };
        store.set_core_rejudge(CORE_VERSION, &next)?;
        return Ok(Some(CoreRejudged {
            before,
            after: next,
            phase_done: true,
            waiting: next.phase >= RETRY_PHASE,
            stalled: totals(&stalls),
            ..CoreRejudged::default()
        }));
    }
    let b = judge_ids(
        store,
        &ids,
        before.after,
        before.phase,
        &engine,
        ctx,
        judge,
        batch_time,
    )?;
    commit(store, before, generation, &engine, b, stalls, ctx, mark)
}

/// Writes one batch of the first two phases and moves the pass past it:
/// the serial pass's batch and a batch from the pool's readers alike.
#[allow(
    clippy::too_many_arguments,
    reason = "the batch's inputs, as rejudge_with's"
)]
fn commit(
    store: &mut Store,
    before: CorePass,
    generation: i64,
    engine: &Engine,
    b: Batch,
    mut stalls: Vec<Stall>,
    ctx: &Backfill<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
) -> Result<Option<CoreRejudged>, Error> {
    if b.tripped() {
        // Most of the batch wouldn't read: hold only what today's core
        // holds among the torrents that did read, and note the range to
        // judge again later, before the pass moves past it, so a restart
        // between the two only notes it again.
        let holds = b.read_holds();
        let Some(applied) = apply_holds(store, generation, epochs(engine), &holds, ctx, mark)?
        else {
            return Ok(Some(CoreRejudged {
                rejected: true,
                before,
                after: before,
                stalled: totals(&stalls),
                ..CoreRejudged::default()
            }));
        };
        // The torrents just held are no longer stored, so not in the range.
        let stall = Stall {
            phase: before.phase,
            after: before.after,
            to: b.last,
            rows: b.rows.saturating_sub(holds.judged as u64),
        };
        let new = add_stall(&mut stalls, stall);
        save_stalls(store, &stalls)?;
        // Under the core gate, what wouldn't read waits to be judged, so
        // the gate moving past the range never serves it unjudged.
        store.put_aside_under_gate(&b.unread)?;
        let after = CorePass {
            after: b.last,
            ..counted(before, &holds, applied.held_back)
        };
        store.set_core_rejudge(CORE_VERSION, &after)?;
        return Ok(Some(CoreRejudged {
            judged: holds.judged,
            held: applied.held,
            before,
            after,
            stall: new.then_some(stall),
            stalled: totals(&stalls),
            ..CoreRejudged::default()
        }));
    }
    let Some(applied) = apply(store, generation, epochs(engine), &b, ctx, mark)? else {
        return Ok(Some(CoreRejudged {
            rejected: true,
            before,
            after: before,
            stalled: totals(&stalls),
            ..CoreRejudged::default()
        }));
    };
    // After the holds commit: a restart between the two judges this batch
    // again, which holds nothing twice (a held torrent is no longer
    // stored).
    let after = CorePass {
        after: b.last,
        ..counted(before, &b, applied.held_back)
    };
    store.set_core_rejudge(CORE_VERSION, &after)?;
    Ok(Some(CoreRejudged {
        judged: b.judged,
        left: b.left,
        held: applied.held,
        before,
        after,
        stalled: totals(&stalls),
        ..CoreRejudged::default()
    }))
}

/// One batch of judging the stored torrents waiting to be judged by
/// today's filter (`list_pending`, [`lodestar_store::flags::LIST_PENDING`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingJudged {
    /// Torrents judged.
    pub judged: usize,
    /// Swarm hashes of the torrents it held back: intake must refuse them.
    pub held: Vec<[u8; 20]>,
    /// The classification rules changed during the batch, so nothing was
    /// written: run it again.
    pub rejected: bool,
    /// The store's lists moved past the engine's: nothing was judged, and
    /// it waits for the engine to catch up.
    pub engine_behind: bool,
    /// The last id the batch reached: the next batch starts after it.
    pub last: i64,
    /// Most of the batch wouldn't read ([`BREAKER`]): only the holds of
    /// those that did were written, the rest keep waiting, unserved, and
    /// the next batch starts after it, so the ids past it aren't held up.
    pub tripped: bool,
    /// Nothing waits after `after`: the next batch starts from the first.
    pub wrapped: bool,
}

/// Judges, by today's filter, up to `limit` of the stored torrents waiting
/// to be judged after id `after` (or as many as [`BATCH_TIME`] allows, at
/// least one), the claims on each first, then the torrents by their own
/// details in one transaction: one it holds back is deleted with its
/// hold written, any other gets exactly the marks today's rules give it
/// and is served again. Only an engine that has caught up with the store's
/// lists judges them. A torrent that can't be judged is held, as in the
/// re-judge. A batch that mostly won't read writes only the holds of those
/// that did ([`PendingJudged::tripped`]). `None` when none waits at all.
pub fn judge_pending(
    store: &mut Store,
    filter: &Handle,
    after: i64,
    limit: usize,
    ctx: &Backfill<'_>,
    reenrich: Option<&std::sync::atomic::AtomicBool>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
) -> Result<Option<PendingJudged>, Error> {
    judge_pending_with(
        store,
        filter,
        after,
        limit,
        ctx,
        reenrich,
        mark,
        &rejudge_core_views,
        BATCH_TIME,
    )
}

/// [`judge_pending`] with the judge and the batch's time given.
#[allow(
    clippy::too_many_arguments,
    reason = "the batch's inputs, as rejudge_with's"
)]
pub(crate) fn judge_pending_with(
    store: &mut Store,
    filter: &Handle,
    after: i64,
    limit: usize,
    ctx: &Backfill<'_>,
    reenrich: Option<&std::sync::atomic::AtomicBool>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
    judge: &Judge<'_>,
    batch_time: Duration,
) -> Result<Option<PendingJudged>, Error> {
    // The generation first, then the rules, as the backfill reads them.
    let generation = store.class_gen()?;
    let engine = filter.current();
    let ids = store.list_pending_after(after, limit.max(1))?;
    if ids.is_empty() {
        if after > 0 && store.list_pending_count()? > 0 {
            return Ok(Some(PendingJudged {
                wrapped: true,
                ..PendingJudged::default()
            }));
        }
        return Ok(None);
    }
    // Judged only by an engine loaded at the store's lists epoch and core
    // epoch: a change to the lists, your rules or the packs puts torrents
    // aside, and the engine loaded with that change judges them.
    let core_epoch = store
        .setting_i64(lodestar_store::CORE_EPOCH_KEY)?
        .unwrap_or(0);
    if engine.lists_epoch < store.lists_epoch()? || engine.core_epoch < core_epoch {
        return Ok(Some(PendingJudged {
            engine_behind: true,
            ..PendingJudged::default()
        }));
    }
    let claims = crate::unverified::Ctx {
        sealer: ctx.sealer,
        quarantine_secs: ctx.quarantine_secs,
        adult: ctx.adult,
        reenrich,
        ..Default::default()
    };
    let Some(ids) = claims_first(store, filter, &engine, &ids, claims, mark, batch_time)? else {
        return Ok(Some(PendingJudged {
            rejected: true,
            ..PendingJudged::default()
        }));
    };
    let b = judge_ids(store, ids, after, 0, &engine, ctx, judge, batch_time)?;
    if b.tripped() {
        let holds = b.read_holds();
        let applied = apply_holds(store, generation, epochs(&engine), &holds, ctx, mark)?;
        return Ok(Some(PendingJudged {
            judged: holds.judged,
            held: applied.map(|a| a.held).unwrap_or_default(),
            last: b.last,
            tripped: true,
            ..PendingJudged::default()
        }));
    }
    let Some(applied) = apply(store, generation, epochs(&engine), &b, ctx, mark)? else {
        return Ok(Some(PendingJudged {
            rejected: true,
            ..PendingJudged::default()
        }));
    };
    Ok(Some(PendingJudged {
        judged: b.judged,
        held: applied.held,
        last: b.last,
        ..PendingJudged::default()
    }))
}

/// Judges the claims on the torrents `ids`, which wait to be judged, for as
/// long as `time` allows, at least one's. Gives those it did, the only ones
/// whose own details are to be judged now: that serves them again. `None`
/// when the rules changed part-way.
pub(crate) fn claims_first<'a>(
    store: &mut Store,
    filter: &Handle,
    engine: &Engine,
    ids: &'a [i64],
    ctx: crate::unverified::Ctx<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
    time: Duration,
) -> Result<Option<&'a [i64]>, Error> {
    let started = Instant::now();
    let mut through = 0;
    for &id in ids {
        if through > 0 && started.elapsed() >= time {
            break;
        }
        if crate::unverified::judge_claims_of(store, filter, engine, id, ctx, mark)?.is_none() {
            return Ok(None);
        }
        through += 1;
    }
    Ok(Some(&ids[..through]))
}

/// The pass's phase once both phases are done and only ranges the breaker
/// stopped are left ([`Stall`]): it's judged again from them, the first
/// first, and the pass stays unfinished until none is left.
pub const RETRY_PHASE: i64 = 3;

/// The settings key the ranges the breaker stopped are kept under, with
/// the core version they're for: `v<version>;<phase>:<after>:<to>:<rows>;…`.
/// Ids and counts only. Not one of the store's pass keys, so it's written
/// here and removed before the pass finishes.
pub const STALLS_KEY: &str = "filter.core.stalled";

/// At most this many ranges are kept. Past it, a new range widens the
/// last of its phase to cover it: a wider range only judges again
/// torrents judged already, which changes nothing.
pub const MAX_STALLS: usize = 1024;

/// A range of stored torrents the breaker stopped: the ids after `after`,
/// up to and including `to`, in `phase`. Only the core's holds on
/// torrents in it that did read were written (they're no longer stored);
/// it's judged again until it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stall {
    pub phase: i64,
    pub after: i64,
    pub to: i64,
    /// The stored torrents it covered when it stopped (a range that
    /// shrinks as it's judged again loses those judged).
    pub rows: u64,
}

/// Ranges the breaker stopped that are still to judge, and their rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stalled {
    pub ranges: u64,
    pub rows: u64,
}

fn totals(stalls: &[Stall]) -> Stalled {
    Stalled {
        ranges: stalls.len() as u64,
        rows: stalls.iter().fold(0, |sum, s| sum.saturating_add(s.rows)),
    }
}

/// The ranges still to judge again ([`Stall`]), and their rows. For tests
/// only: it reads the pass through the store's write path (a write
/// transaction), so it's no status read beside the writer, which reports
/// these as gauges instead.
#[doc(hidden)]
pub fn stalled(store: &mut Store) -> Result<Stalled, Error> {
    let start = match store.core_rejudge_due(CORE_VERSION)? {
        Some(pass) => pass.start,
        None => return Ok(Stalled::default()),
    };
    Ok(totals(&load_stalls(store, start)?))
}

/// The stalled ranges kept for today's core. Ranges kept for another core
/// are for a pass that's gone (a new one judges every torrent again). A
/// value that won't read is taken as every torrent of the pass, in both
/// phases, so nothing it named is ever left unjudged.
fn load_stalls(store: &mut Store, start: i64) -> Result<Vec<Stall>, Error> {
    let text = match store.setting_text(STALLS_KEY) {
        Ok(Some(text)) => text,
        Ok(None) => return Ok(Vec::new()),
        Err(e) if row_level(&e) => return Ok(everything(start)),
        Err(e) => return Err(e),
    };
    match parse_stalls(&text) {
        Some((version, stalls)) if version == CORE_VERSION => Ok(stalls),
        Some(_) => Ok(Vec::new()),
        None => Ok(everything(start)),
    }
}

fn everything(start: i64) -> Vec<Stall> {
    (1..=2)
        .map(|phase| Stall {
            phase,
            after: start,
            to: i64::MAX,
            rows: 0,
        })
        .collect()
}

fn parse_stalls(text: &str) -> Option<(i64, Vec<Stall>)> {
    let mut parts = text.split(';');
    let version = parts.next()?.strip_prefix('v')?.parse().ok()?;
    let stalls = parts
        .map(|part| {
            let mut f = part.split(':');
            let stall = Stall {
                phase: f.next()?.parse().ok()?,
                after: f.next()?.parse().ok()?,
                to: f.next()?.parse().ok()?,
                rows: f.next()?.parse().ok()?,
            };
            (f.next().is_none() && (1..=2).contains(&stall.phase) && stall.after < stall.to)
                .then_some(stall)
        })
        .collect::<Option<Vec<_>>>()?;
    Some((version, stalls))
}

fn format_stalls(stalls: &[Stall]) -> String {
    let mut text = format!("v{CORE_VERSION}");
    for s in stalls {
        text.push_str(&format!(";{}:{}:{}:{}", s.phase, s.after, s.to, s.rows));
    }
    text
}

fn save_stalls(store: &mut Store, stalls: &[Stall]) -> Result<(), Error> {
    if stalls.is_empty() {
        store.update_settings_text(&[], &[STALLS_KEY])
    } else {
        store.update_settings_text(&[(STALLS_KEY, &format_stalls(stalls))], &[])
    }
}

/// Adds `new` to the ranges: one that starts inside a range of its phase,
/// or where it ends, is merged into it, reaching the further of the two
/// (a restart repeats the batch it stopped at, which may reach further or
/// less far, and a run of stopped batches follows on), and past
/// [`MAX_STALLS`] it widens the last of its phase. Returns whether it's a
/// range of its own, so a run of batches the breaker stops is logged once,
/// not once a batch.
fn add_stall(stalls: &mut Vec<Stall>, new: Stall) -> bool {
    // Of the ranges of its phase it starts inside (more than one once
    // widening past `MAX_STALLS` has made them overlap), the one reaching
    // furthest, so the fewest rows are added and none twice; the earliest
    // of those on a tie.
    let containing = stalls
        .iter()
        .enumerate()
        .filter(|(_, s)| s.phase == new.phase && s.after <= new.after && new.after <= s.to)
        .fold(None::<(usize, i64)>, |best, (i, s)| match best {
            Some((_, to)) if to >= s.to => best,
            _ => Some((i, s.to)),
        });
    if let Some((i, _)) = containing {
        let s = &mut stalls[i];
        if new.to > s.to {
            // The rows past the old end, in proportion to the ids the new
            // range covers there (all of them when it follows on). That
            // share is at most `new.rows` (`beyond` <= `span`), which is
            // what a product too large to hold is capped at.
            let span = i128::from(new.to) - i128::from(new.after);
            let beyond = i128::from(new.to) - i128::from(s.to);
            let extra = i128::from(new.rows)
                .checked_mul(beyond)
                .map_or(i128::from(new.rows), |p| p / span);
            s.rows = s
                .rows
                .saturating_add(u64::try_from(extra).unwrap_or(u64::MAX));
            s.to = new.to;
        }
        return false;
    }
    if stalls.len() >= MAX_STALLS
        && let Some(s) = stalls.iter_mut().rev().find(|s| s.phase == new.phase)
    {
        s.after = s.after.min(new.after);
        s.to = s.to.max(new.to);
        s.rows = s.rows.saturating_add(new.rows);
        return false;
    }
    stalls.push(new);
    true
}

/// Records the store as judged by today's core, the stalled ranges' key
/// first: a restart between the two finds no range left and finishes.
/// `false`, with nothing recorded as judged, when the core changed since
/// the pass was read ([`CorePass::epoch`]): it starts again.
fn finish(store: &mut Store, epoch: i64) -> Result<bool, Error> {
    store.update_settings_text(&[], &[STALLS_KEY])?;
    store.finish_core_rejudge_from(CORE_VERSION, epoch)
}

/// One batch from the first stalled range, in that range's phase. The
/// breaker stops it again: the range goes to the back of the list, so the
/// next try starts with another, and this fails with [`BREAKER`] for the
/// caller to wait. Once the range is judged through, it's removed; once
/// none is left, the pass finishes.
#[allow(
    clippy::too_many_arguments,
    reason = "the batch's inputs, as rejudge_with's"
)]
fn retry_stall(
    store: &mut Store,
    filter: &Handle,
    limit: usize,
    ctx: &Backfill<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
    judge: &Judge<'_>,
    batch_time: Duration,
    before: CorePass,
    mut stalls: Vec<Stall>,
) -> Result<Option<CoreRejudged>, Error> {
    let Some(&stall) = stalls.first() else {
        if !finish(store, before.epoch)? {
            return Ok(Some(CoreRejudged {
                before,
                after: before,
                ..CoreRejudged::default()
            }));
        }
        return Ok(Some(CoreRejudged {
            before,
            after: before,
            phase_done: true,
            finished: true,
            ..CoreRejudged::default()
        }));
    };
    let generation = store.class_gen()?;
    let engine = filter.current();
    let limit = limit.max(1);
    let listed = store.ids_after(stall.after, limit)?;
    let ids: Vec<i64> = listed
        .iter()
        .copied()
        .filter(|&id| id <= stall.to)
        .collect();
    let rest = |stalls: &mut Vec<Stall>| stalls.remove(0);
    if ids.is_empty() {
        // Nothing left in it (judged, or no longer stored).
        rest(&mut stalls);
        save_stalls(store, &stalls)?;
        return Ok(Some(CoreRejudged {
            before,
            after: before,
            waiting: true,
            cleared: Some(stall),
            stalled: totals(&stalls),
            ..CoreRejudged::default()
        }));
    }
    let b = judge_ids(
        store,
        &ids,
        stall.after,
        stall.phase,
        &engine,
        ctx,
        judge,
        batch_time,
    )?;
    if b.tripped() {
        // Hold what today's core holds among the torrents that did read,
        // then send the range to the back of the list, whole.
        let holds = b.read_holds();
        let Some(applied) = apply_holds(store, generation, epochs(&engine), &holds, ctx, mark)?
        else {
            return Ok(Some(CoreRejudged {
                rejected: true,
                before,
                after: before,
                waiting: true,
                stalled: totals(&stalls),
                ..CoreRejudged::default()
            }));
        };
        let mut s = rest(&mut stalls);
        s.rows = s.rows.saturating_sub(holds.judged as u64);
        stalls.push(s);
        save_stalls(store, &stalls)?;
        if applied.held_back > 0 {
            store.set_core_rejudge(CORE_VERSION, &counted(before, &holds, applied.held_back))?;
        }
        return Err(Error::Invalid(BREAKER));
    }
    let Some(applied) = apply(store, generation, epochs(&engine), &b, ctx, mark)? else {
        return Ok(Some(CoreRejudged {
            rejected: true,
            before,
            after: before,
            waiting: true,
            stalled: totals(&stalls),
            ..CoreRejudged::default()
        }));
    };
    // Judged through when the batch reached the range's end: its last id,
    // or every id listed and none past them inside it.
    let through = b.last >= stall.to
        || (b.last == *ids.last().expect("not empty")
            && (listed.len() < limit || listed.len() > ids.len()));
    let cleared = if through {
        rest(&mut stalls);
        Some(stall)
    } else {
        let s = &mut stalls[0];
        s.after = b.last;
        s.rows = s.rows.saturating_sub(b.rows);
        None
    };
    save_stalls(store, &stalls)?;
    let after = counted(before, &b, applied.held_back);
    store.set_core_rejudge(CORE_VERSION, &after)?;
    Ok(Some(CoreRejudged {
        judged: b.judged,
        left: b.left,
        held: applied.held,
        before,
        after,
        waiting: true,
        cleared,
        stalled: totals(&stalls),
        ..CoreRejudged::default()
    }))
}

/// One batch's judgments, before anything is written.
struct Batch {
    refilings: Vec<Refiling>,
    /// The ids judged from rows that read: each gets exactly the marks
    /// its refiling carries, none without one.
    read: Vec<i64>,
    /// The ids among `refilings` held because they wouldn't read.
    unread: Vec<i64>,
    judged: usize,
    left: usize,
    unjudged: usize,
    /// The last id it reached, and how many ids it reached.
    last: i64,
    rows: u64,
}

impl Batch {
    /// An empty batch after id `from`.
    fn from(from: i64) -> Batch {
        Batch {
            refilings: Vec::new(),
            read: Vec::new(),
            unread: Vec::new(),
            judged: 0,
            left: 0,
            unjudged: 0,
            last: from,
            rows: 0,
        }
    }

    /// Counts one torrent's judgment in.
    fn push(&mut self, id: i64, row: Row) {
        self.last = id;
        self.rows += 1;
        match row {
            Row::Gone => {}
            Row::Left => self.left += 1,
            Row::Judged(refiling, unread) => {
                self.judged += 1;
                self.unjudged += usize::from(unread);
                if unread {
                    self.unread.push(id);
                } else {
                    self.read.push(id);
                }
                self.refilings.extend(refiling);
            }
        }
    }

    /// Most of the batch wouldn't read: the store failing, not its
    /// torrents.
    fn tripped(&self) -> bool {
        self.unjudged > BREAKER_ROWS && self.unjudged * 2 > self.judged + self.left
    }

    /// What a batch the breaker stopped still holds: today's core's holds
    /// on torrents that did read, so none is left shown because its
    /// neighbours won't read. The range is judged again all the same; a
    /// torrent held now is no longer stored then.
    fn read_holds(&self) -> Batch {
        let unread: std::collections::HashSet<i64> = self.unread.iter().copied().collect();
        let refilings: Vec<Refiling> = self
            .refilings
            .iter()
            .filter(|r| r.held.is_some() && !unread.contains(&r.id))
            .cloned()
            .collect();
        Batch {
            judged: refilings.len(),
            refilings,
            read: Vec::new(),
            unread: Vec::new(),
            left: 0,
            unjudged: 0,
            last: self.last,
            rows: self.rows,
        }
    }
}

/// Judges `ids` (after `from`) in `phase`, as many as `batch_time`
/// ([`BATCH_TIME`] outside tests) allows (at least one).
#[allow(
    clippy::too_many_arguments,
    reason = "a batch's inputs, its time among them"
)]
fn judge_ids(
    store: &mut Store,
    ids: &[i64],
    from: i64,
    phase: i64,
    engine: &Engine,
    ctx: &Backfill<'_>,
    judge: &Judge<'_>,
    batch_time: Duration,
) -> Result<Batch, Error> {
    let now = crate::unix_now();
    let started = Instant::now();
    let mut b = Batch::from(from);
    for &id in ids {
        if b.rows > 0 && started.elapsed() >= batch_time {
            break;
        }
        let row = judge_one(store, id, phase, engine, ctx, now, judge)?;
        b.push(id, row);
    }
    Ok(b)
}

/// One torrent judged, as [`judge_row`] judges it, the whole of it under
/// `catch_unwind`: a panic anywhere in it holds that torrent and the batch
/// goes on. Only an error that isn't the torrent's own fails it.
pub(crate) fn judge_one(
    store: &mut Store,
    id: i64,
    phase: i64,
    engine: &Engine,
    ctx: &Backfill<'_>,
    now: i64,
    judge: &Judge<'_>,
) -> Result<Row, Error> {
    let row = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        judge_row(store, id, phase, engine, ctx, now, judge)
    }));
    match row {
        Ok(Ok(row)) => Ok(row),
        Ok(Err(e)) if !row_level(&e) => Err(e),
        // Its rows won't read, or judging it panicked: held under CS-0a
        // by the hashes as stored, and deleted. A row whose hashes won't
        // read either is deleted with no hold, counted as held (it's no
        // longer shown).
        Ok(Err(_)) | Err(_) => unread(store, id, engine),
    }
}

/// Stored torrent `id` held because it can't be judged, by the hashes as
/// stored. A row whose hashes won't read either is deleted with no hold,
/// counted as held (it's no longer shown).
pub(crate) fn unread(store: &Store, id: i64, engine: &Engine) -> Result<Row, Error> {
    let hashes = match store.raw_hashes(id) {
        Ok(h) => h,
        Err(e) if row_level(&e) => Vec::new(),
        Err(e) => return Err(e),
    };
    Ok(Row::Judged(
        Some(Refiling::unread(id, hashes, &engine.unjudgeable())),
        true,
    ))
}

/// What a batch's write held.
struct Applied {
    held: Vec<[u8; 20]>,
    held_back: usize,
}

/// Writes a batch's refilings in one transaction (a held torrent is
/// deleted with its hold written; every other torrent judged gets exactly
/// the marks today's rules give it), marking the hashes it holds for
/// intake first. `None` when the rules changed under it, so nothing was
/// written. `lists_epoch` is the judging engine's
/// ([`Store::set_rejudged_at`]).
/// The epochs an engine was loaded at: its lists' and its core's (your
/// rules, the packs and the core switches).
fn epochs(engine: &Engine) -> (i64, i64) {
    (engine.lists_epoch, engine.core_epoch)
}

fn apply(
    store: &mut Store,
    generation: i64,
    (lists_epoch, core_epoch): (i64, i64),
    b: &Batch,
    ctx: &Backfill<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
) -> Result<Option<Applied>, Error> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let refiled: Vec<_> = b
        .refilings
        .iter()
        .map(|r| r.refiled(now, now + ctx.quarantine_secs))
        .collect();
    let held_back = b.refilings.iter().filter(|r| r.held.is_some()).count();
    let held: Vec<[u8; 20]> = b
        .refilings
        .iter()
        .filter(|r| r.held.is_some())
        .flat_map(|r| r.hashes.iter().copied())
        .collect();
    if !held.is_empty() {
        mark(store, &held);
    }
    if store
        .set_rejudged_by(generation, lists_epoch, core_epoch, &refiled, &b.read)?
        .is_none()
    {
        return Ok(None);
    }
    Ok(Some(Applied { held, held_back }))
}

/// [`apply`] for a batch the breaker stopped ([`Batch::read_holds`]): with
/// nothing to hold, nothing is written.
fn apply_holds(
    store: &mut Store,
    generation: i64,
    epochs: (i64, i64),
    holds: &Batch,
    ctx: &Backfill<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
) -> Result<Option<Applied>, Error> {
    if holds.refilings.is_empty() {
        return Ok(Some(Applied {
            held: Vec::new(),
            held_back: 0,
        }));
    }
    apply(store, generation, epochs, holds, ctx, mark)
}

/// The pass's totals with a written batch counted.
fn counted(before: CorePass, b: &Batch, held_back: usize) -> CorePass {
    CorePass {
        found: before.found + b.judged as i64,
        held: before.held + held_back as i64,
        unreadable: before.unreadable + b.unjudged as i64,
        ..before
    }
}

/// Whether the error is the breaker's ([`BREAKER`]).
pub fn is_breaker(e: &Error) -> bool {
    matches!(e, Error::Invalid(m) if *m == BREAKER)
}

/// One stored torrent judged again in `phase`, or left for the other: an
/// error from its own rows is the caller's to hold.
fn judge_row(
    store: &mut Store,
    id: i64,
    phase: i64,
    engine: &Engine,
    ctx: &Backfill<'_>,
    now: i64,
    judge: &Judge<'_>,
) -> Result<Row, Error> {
    Ok(match read_row(store, id, phase, ctx)? {
        Fetched::Gone => Row::Gone,
        Fetched::Left => Row::Left,
        Fetched::Read(r) => judge_read(&r, engine, ctx, now, judge),
    })
}

/// What a judgment of one stored torrent reads from the store.
pub(crate) struct Read {
    pub(crate) row: TorrentRow,
    pub(crate) files: Vec<FileInfo>,
    pub(crate) legacy: Option<lodestar_metainfo::TextEncoding>,
    also_adult: bool,
    pub(crate) not_junk: bool,
    partners: Vec<[u8; 20]>,
}

/// One stored torrent's rows, read for its judgment in `phase`.
pub(crate) enum Fetched {
    /// No longer stored.
    Gone,
    /// Judged in the other phase.
    Left,
    Read(Box<Read>),
}

/// Reads what [`judge_read`] judges stored torrent `id` by, and whether
/// `phase` judges it at all: every store read of its judgment, so a
/// reader can end its transaction before judging. An error from its own
/// rows is the caller's to hold.
pub(crate) fn read_row(
    store: &mut Store,
    id: i64,
    phase: i64,
    ctx: &Backfill<'_>,
) -> Result<Fetched, Error> {
    let Some(row) = store.torrent_any(id)? else {
        return Ok(Fetched::Gone);
    };
    let (files, tree_encoding) = match store.files_bounded(id, &FILES_BOUND)? {
        Some(tree) => (
            file_infos(
                &tree.files,
                tree.encoding,
                lodestar_store::hold_sig::layout(row.piece_len, row.flags),
            ),
            tree.encoding,
        ),
        // No file list: nothing to judge it by.
        None => return Err(Error::Corrupt("no file list")),
    };
    let legacy = store.legacy_encoding(id, tree_encoding)?;
    // The first phase judges what the earlier core may have judged
    // differently, the second every other torrent.
    // Phase 0 (torrents waiting to be judged) judges every one.
    // A torrent with another reading is judged first.
    if phase != 0 {
        let other = Other::of(&row.name, &files, legacy).is_some();
        let item = Item {
            hashes: &[],
            name: &row.name,
            files: &files,
            content_type: ContentType::Other,
        };
        if (other || rejudge_first(&item)) != (phase == 1) {
            return Ok(Fetched::Left);
        }
    }
    let own = store
        .correction(id)?
        .map(crate::enrich::correction)
        .unwrap_or_default();
    // Your Is adult correction, or an always-adult source whatever your
    // correction says: read as Adult too. A Not adult correction changes
    // nothing the core sees.
    let source_adult = ctx.adult.any(row.sources);
    let own = crate::source_adult::correction(own, row.sources, ctx.adult);
    // The hashes paired with its own: what's held or listed under a
    // hybrid's other form holds it too.
    let own_hashes: Vec<[u8; 20]> = std::iter::once(row.info_hash.0)
        .chain(row.info_hash_v2.map(|h| h.truncated().0))
        .collect();
    let partners = store.swarm_partners(&own_hashes)?;
    Ok(Fetched::Read(Box::new(Read {
        also_adult: own.adult == Some(true) || source_adult,
        not_junk: own.not_junk,
        row,
        files,
        legacy,
        partners,
    })))
}

/// Today's core on a torrent [`read_row`] read: no store read.
pub(crate) fn judge_read(
    r: &Read,
    engine: &Engine,
    ctx: &Backfill<'_>,
    now: i64,
    judge: &Judge<'_>,
) -> Row {
    let other = Other::of(&r.row.name, &r.files, r.legacy);
    let stored = Stored {
        also_adult: r.also_adult,
        not_junk: r.not_junk,
        partners: &r.partners,
    };
    let judged = judge(&r.row, &r.files, &other, &stored, engine, now);
    let refiling = judged.map(|(d, adult_hold)| Refiling {
        adult_hold,
        ..Refiling::new(&r.row, &d, ctx.sealer)
    });
    Row::Judged(refiling, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_filter::{Core, CsList, Lists, Sealer, Switches, TermSet};
    use lodestar_store::StoreConfig;

    mod parallel;
    /// The re-judge over a store, batch by batch (formerly the integration
    /// test `tests/core_rejudge.rs`).
    mod pending;
    mod rejudge_version;
    mod stored;
    mod toggle;

    fn add(store: &mut Store, name: &str) -> (i64, [u8; 20]) {
        use lodestar_bencode::{OwnedValue, to_vec};
        let raw = to_vec(&OwnedValue::Dict(
            [
                (b"length".to_vec(), OwnedValue::Int(1 << 30)),
                (
                    b"name".to_vec(),
                    OwnedValue::Bytes(name.as_bytes().to_vec()),
                ),
                (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
            ]
            .into_iter()
            .collect(),
        ));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let id = store
            .insert(&[lodestar_store::NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: lodestar_store::SourceId::new(0).unwrap(),
            }])
            .unwrap()[0]
            .id();
        (id, info.primary_hash().0)
    }

    fn stall(phase: i64, after: i64, to: i64, rows: u64) -> Stall {
        Stall {
            phase,
            after,
            to,
            rows,
        }
    }

    #[test]
    fn stalled_ranges_round_trip_and_bad_text_is_refused() {
        let stalls = vec![stall(1, 0, 32, 32), stall(2, 40, 90, 17)];
        let text = format_stalls(&stalls);
        assert_eq!(parse_stalls(&text), Some((CORE_VERSION, stalls)));
        assert_eq!(
            parse_stalls(&format_stalls(&[])),
            Some((CORE_VERSION, vec![]))
        );
        for bad in [
            "",
            "x1;1:0:2:2",
            "v1;1:0:2",
            "v1;1:0:2:2:9",
            "v1;3:0:2:2",
            "v1;1:5:5:0",
            "v1;1:a:2:2",
            "v1;;",
        ] {
            assert_eq!(parse_stalls(bad), None, "{bad}");
        }
    }

    /// Text that won't read is taken as every torrent of the pass, in
    /// both phases; ranges kept for another core are for a pass that's
    /// gone.
    #[test]
    fn unreadable_or_other_cores_stalls() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        store
            .update_settings_text(&[(STALLS_KEY, "not ranges")], &[])
            .unwrap();
        assert_eq!(
            load_stalls(&mut store, 7).unwrap(),
            [stall(1, 7, i64::MAX, 0), stall(2, 7, i64::MAX, 0)]
        );
        let other = format!("v{};1:0:9:9", CORE_VERSION + 1);
        store
            .update_settings_text(&[(STALLS_KEY, &other)], &[])
            .unwrap();
        assert_eq!(load_stalls(&mut store, 7).unwrap(), []);
        save_stalls(&mut store, &[stall(1, 0, 9, 9)]).unwrap();
        assert_eq!(load_stalls(&mut store, 7).unwrap(), [stall(1, 0, 9, 9)]);
        save_stalls(&mut store, &[]).unwrap();
        assert_eq!(store.setting_text(STALLS_KEY).unwrap(), None);
    }

    /// The same range again is kept once, one that follows a range of its
    /// phase extends it, and past the cap a new range widens the last of
    /// its phase.
    #[test]
    fn stalled_ranges_merge() {
        let mut stalls = Vec::new();
        assert!(add_stall(&mut stalls, stall(1, 0, 32, 32)), "new");
        assert!(!add_stall(&mut stalls, stall(1, 0, 32, 32)), "the same");
        assert!(!add_stall(&mut stalls, stall(1, 8, 16, 8)), "inside");
        assert!(
            !add_stall(&mut stalls, stall(1, 0, 20, 20)),
            "a shorter restart"
        );
        assert_eq!(stalls, [stall(1, 0, 32, 32)]);
        // A restarted batch that reaches further: one range, not two.
        assert!(
            !add_stall(&mut stalls, stall(1, 0, 40, 40)),
            "a longer restart"
        );
        assert_eq!(stalls, [stall(1, 0, 40, 40)]);
        stalls[0] = stall(1, 0, 32, 32);
        assert!(!add_stall(&mut stalls, stall(1, 32, 64, 30)), "extends");
        assert_eq!(stalls, [stall(1, 0, 64, 62)]);
        // A restart inside a range extended since (a crash after the run
        // went on): merged, and its rows past the old end added, in
        // proportion (6 of its 38 ids).
        assert!(
            !add_stall(&mut stalls, stall(1, 32, 70, 38)),
            "a restart inside"
        );
        assert_eq!(stalls, [stall(1, 0, 70, 68)]);
        stalls[0] = stall(1, 0, 64, 62);
        assert!(add_stall(&mut stalls, stall(2, 32, 64, 30)), "other phase");
        assert!(add_stall(&mut stalls, stall(1, 100, 120, 5)), "apart");
        // Rows never overflow, whatever a kept value says.
        stalls[0].rows = u64::MAX;
        assert!(!add_stall(&mut stalls, stall(1, 64, 70, 6)));
        assert_eq!(stalls[0].rows, u64::MAX);
        assert_eq!(totals(&stalls).rows, u64::MAX);
        stalls[0].rows = 62;
        assert_eq!(stalls.len(), 3);
        let mut full: Vec<Stall> = (0..MAX_STALLS as i64)
            .map(|i| stall(1 + i % 2, i * 10, i * 10 + 5, 1))
            .collect();
        assert!(
            !add_stall(&mut full, stall(1, 1_000_000, 1_000_010, 4)),
            "widens"
        );
        assert_eq!(full.len(), MAX_STALLS);
        let last = full.iter().rfind(|s| s.phase == 1).unwrap();
        assert_eq!((last.to, last.rows), (1_000_010, 5));
        assert_eq!(totals(&full).rows, MAX_STALLS as u64 + 4);
    }

    /// X-rejudge-stall-nits: the rows past the old end are worked out
    /// without overflowing at the edges of the ids and of the rows: a
    /// product too large to hold is capped at the new range's rows, which
    /// is all of them when it follows on.
    #[test]
    fn the_share_past_the_end_never_overflows() {
        let mut stalls = vec![stall(1, i64::MIN, i64::MIN + 1, 0)];
        assert!(!add_stall(
            &mut stalls,
            stall(1, i64::MIN + 1, i64::MAX, u64::MAX)
        ));
        assert_eq!(stalls, [stall(1, i64::MIN, i64::MAX, u64::MAX)]);
        // Just inside the edge, the share is still exact: half the ids,
        // half the rows.
        let mut stalls = vec![stall(1, 0, 50, 0)];
        assert!(!add_stall(&mut stalls, stall(1, 0, 100, u64::MAX - 1)));
        assert_eq!(stalls[0].rows, (u64::MAX - 1) / 2);
    }

    /// X-rejudge-stall-nits: when ranges of its phase overlap (widening past
    /// the cap can make them), a new range starting inside more than one is
    /// merged into the one reaching furthest, so its rows are added once
    /// and only past that end; the others are left as they were.
    #[test]
    fn a_range_inside_several_merges_into_the_furthest() {
        let mut stalls = vec![
            stall(1, 0, 40, 40),
            stall(2, 0, 100, 100),
            stall(1, 10, 80, 70),
            stall(1, 20, 60, 40),
        ];
        // Starts inside all three phase-1 ranges and reaches 90: 10 of its
        // 60 ids are past the furthest end (80).
        assert!(!add_stall(&mut stalls, stall(1, 30, 90, 60)));
        assert_eq!(
            stalls,
            [
                stall(1, 0, 40, 40),
                stall(2, 0, 100, 100),
                stall(1, 10, 90, 80),
                stall(1, 20, 60, 40),
            ]
        );
        // A tie goes to the earliest.
        let mut tied = vec![stall(1, 0, 50, 10), stall(1, 10, 50, 10)];
        assert!(!add_stall(&mut tied, stall(1, 20, 60, 40)));
        assert_eq!(tied, [stall(1, 0, 60, 20), stall(1, 10, 50, 10)]);
    }

    /// Judging one torrent panics: that torrent is held under CS-0a and
    /// deleted, and the batch goes on to the next, which is judged.
    #[test]
    fn a_panic_judging_one_torrent_holds_it_and_the_batch_goes_on() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let long = |n: &str| format!("{}{n}", "word ".repeat(600));
        let (bad, bad_hash) = add(&mut store, &long("panics here"));
        let (good, _) = add(&mut store, &long("plain film"));
        let filter = Handle::new(Engine::new(Core::new(
            Lists {
                sexual: TermSet::of(&["lexa"]),
                child_roles: TermSet::of(&["rolea"]),
                codes: TermSet::of(&["codex"]),
            },
            CsList::default(),
            Switches::default(),
        )));
        let sealer = Sealer::new(&[9; 32]);
        let ctx = Backfill {
            filter: Some(&filter),
            sealer: Some(&sealer),
            quarantine_secs: 86_400,
            adult: Default::default(),
        };
        let judge = |row: &TorrentRow,
                     files: &[FileInfo],
                     other: &Other<'_>,
                     stored: &Stored<'_>,
                     e: &Engine,
                     now| {
            assert!(!row.name.contains("panics"), "judging failed");
            rejudge_core_views(row, files, other, stored, e, now)
        };
        // A batch time it can't reach: the panic's backtrace (with
        // `RUST_BACKTRACE` set, slow in a debug build) mustn't end the batch
        // before the next torrent.
        let b = rejudge_with(&mut store, &filter, 10, &ctx, &|_, _| {}, &judge, UNREACHED)
            .unwrap()
            .unwrap();
        assert_eq!(
            (b.judged, b.held.clone(), b.after.unreadable),
            (2, vec![bad_hash], 1)
        );
        assert!(store.torrent(bad).unwrap().is_none());
        assert!(store.torrent(good).unwrap().is_some());
        assert_eq!(
            store.quarantine_rule(&bad_hash).unwrap().as_deref(),
            Some("CS-0a")
        );
    }

    /// A stored torrent with another reading is judged in its other view
    /// too, and in the first phase; the heaviest verdict holds it. One
    /// with no other reading is judged once.
    #[test]
    fn the_rejudge_judges_every_reading() {
        use lodestar_bencode::{OwnedValue, to_vec};
        let gbk = lodestar_metainfo::TextEncoding::for_label(b"gbk").unwrap();
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let mut add_path = |seg: Vec<u8>| {
            let file = OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(1)),
                    (
                        b"path".to_vec(),
                        OwnedValue::List(vec![OwnedValue::Bytes(seg)]),
                    ),
                ]
                .into_iter()
                .collect(),
            );
            let raw = to_vec(&OwnedValue::Dict(
                [
                    (b"files".to_vec(), OwnedValue::List(vec![file])),
                    (b"name".to_vec(), OwnedValue::Bytes(b"Name".to_vec())),
                    (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
                ]
                .into_iter()
                .collect(),
            ));
            let opts = lodestar_metainfo::ParseOptions {
                encoding_hint: Some(gbk),
                ..Default::default()
            };
            let info = lodestar_metainfo::Info::parse_with(&raw, &opts).unwrap();
            let inserted = store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: 0,
                    source: lodestar_store::SourceId::new(0).unwrap(),
                }])
                .unwrap();
            let id = inserted[0].id();
            (id, info.primary_hash().0)
        };
        let (legacy, legacy_hash) = add_path(gbk.encode_exact("第一集").unwrap());
        let (plain, _) = add_path(b"plain.mkv".to_vec());
        let filter = Handle::new(Engine::new(Core::new(
            Lists {
                sexual: TermSet::of(&["lexa"]),
                child_roles: TermSet::of(&["rolea"]),
                codes: TermSet::of(&["codex"]),
            },
            CsList::default(),
            Switches::default(),
        )));
        let ctx = Backfill {
            filter: Some(&filter),
            sealer: None,
            quarantine_secs: 86_400,
            adult: Default::default(),
        };
        // Holds only what it reads in a view: a path with the other
        // readings ahead of the kept text.
        let seen = std::sync::Mutex::new(Vec::new());
        let judge = |row: &TorrentRow,
                     files: &[FileInfo],
                     other: &Other<'_>,
                     _: &Stored<'_>,
                     e: &Engine,
                     _| {
            let kept = files.iter().any(|f| f.path.iter().any(|s| s.contains(' ')));
            let mut view = false;
            let _ = other.each_view(|_, fs| {
                view |= fs.iter().any(|f| f.path.iter().any(|s| s.contains(' ')));
            });
            seen.lock().unwrap().push((row.id, kept, view));
            view.then(|| (e.unjudgeable(), false))
        };
        let b = rejudge_with(&mut store, &filter, 10, &ctx, &|_, _| {}, &judge, UNREACHED)
            .unwrap()
            .unwrap();
        assert_eq!(b.before.phase, 1);
        assert_eq!(b.held, vec![legacy_hash]);
        assert!(store.torrent(legacy).unwrap().is_none());
        assert_eq!(*seen.lock().unwrap(), [(legacy, false, true)]);
        // The second phase judges the other, once.
        seen.lock().unwrap().clear();
        for _ in 0..4 {
            let Some(b) =
                rejudge_with(&mut store, &filter, 10, &ctx, &|_, _| {}, &judge, UNREACHED).unwrap()
            else {
                break;
            };
            if b.finished {
                break;
            }
        }
        assert_eq!(*seen.lock().unwrap(), [(plain, false, false)]);
        assert!(store.torrent(plain).unwrap().is_some());
    }

    /// A batch time no test reaches.
    const UNREACHED: Duration = Duration::from_secs(3600);

    /// X-flake-rejudge-panic-time: the real [`BATCH_TIME`] still ends a
    /// batch. A judge that takes it all on the first torrent leaves the
    /// next for the next batch; given time it can't reach, both are judged.
    #[test]
    fn the_batch_time_ends_a_batch() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        // Long names, as the panic test's, so each reaches the judge.
        let long = |n: &str| format!("{n} {}", "word ".repeat(600));
        let (first, _) = add(&mut store, &long("first film"));
        let (second, _) = add(&mut store, &long("second film"));
        let filter = Handle::new(Engine::new(Core::new(
            Lists {
                sexual: TermSet::of(&["lexa"]),
                child_roles: TermSet::of(&["rolea"]),
                codes: TermSet::of(&["codex"]),
            },
            CsList::default(),
            Switches::default(),
        )));
        let ctx = Backfill {
            filter: Some(&filter),
            sealer: None,
            quarantine_secs: 86_400,
            adult: Default::default(),
        };
        // Takes the whole batch time on the first torrent: waits on the
        // condition the batch checks, not for a fixed time.
        let slow = |row: &TorrentRow,
                    files: &[FileInfo],
                    other: &Other<'_>,
                    stored: &Stored<'_>,
                    e: &Engine,
                    now| {
            if row.name.starts_with("first") {
                let started = Instant::now();
                while started.elapsed() < BATCH_TIME {
                    std::hint::spin_loop();
                }
            }
            rejudge_core_views(row, files, other, stored, e, now)
        };
        let b = rejudge_with(&mut store, &filter, 10, &ctx, &|_, _| {}, &slow, BATCH_TIME)
            .unwrap()
            .unwrap();
        assert_eq!((b.judged, b.after.after), (1, first));
        let b = rejudge_with(&mut store, &filter, 10, &ctx, &|_, _| {}, &slow, UNREACHED)
            .unwrap()
            .unwrap();
        assert_eq!((b.judged, b.after.after), (1, second));
    }
}
