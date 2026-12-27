//! Enrichment (architecture §6, §19.4): the release parse and the
//! classification of a torrent, from its name and file list, in the form
//! the store keeps (`Enriched`). Workers run it in the prepare step; the
//! coordinator runs it for torrents that arrive without it (imports,
//! torrents stored before M3, records from an older parser).

use lodestar_classify::{
    Classification, ContentType, Correction, ENRICHMENT_VERSION, EnrichmentMatch, FileInfo,
    MatchKind, Record, classify_enriched,
};
use lodestar_filter::CORE_VERSION;
use lodestar_filter::reclassify::{Reclassified, Refiling, reclassify_row, reclassify_row_views};
use lodestar_filter::{Handle, Sealer};
use lodestar_metainfo::{File, TextEncoding};
use lodestar_store::claims::{AdultEnrichment, AdultKind};
use lodestar_store::{Enriched, Store, TorrentRow};

use crate::core_rejudge::{BREAKER, Fetched, Row, mostly, read_row, row_level, unread};
use crate::source_adult::AdultSources;

pub use lodestar_filter::reclassify::enrich_corrected;

pub use lodestar_classify::file_infos;

/// A torrent's stored file list for a reader that walks many torrents:
/// one the store refuses ([`lodestar_store::Error::FileListRefused`]) reads
/// as none, with one warning naming the torrent, so the walk carries on.
/// Any other error is returned.
pub fn stored_files(
    store: &mut Store,
    id: i64,
) -> Result<Option<lodestar_store::FileTree>, lodestar_store::Error> {
    match store.files(id) {
        Err(lodestar_store::Error::FileListRefused) => {
            lodestar_log::log_event!(crate::log_events::FILE_LIST_REFUSED, torrent_id = id as u64);
            Ok(None)
        }
        read => read,
    }
}

/// The enrichment of a torrent with this name and file list.
pub fn enrich(
    name: &str,
    files: &[File],
    encoding: TextEncoding,
    layout: lodestar_classify::payload::Layout,
) -> Enriched {
    enrich_infos(name, &file_infos(files, encoding, layout)).0
}

/// The enrichment of a torrent from its decoded file list, and the
/// classification it came from (for the filter).
pub fn enrich_infos(name: &str, files: &[FileInfo]) -> (Enriched, Classification) {
    enrich_corrected(name, files, Correction::default())
}

/// Enriches up to `limit` stored torrents after `after` (by id) whose
/// enrichment is missing or outdated, and logs them for re-indexing.
/// Returns the last id looked at and how many were enriched, or `None`
/// when none are left.
pub fn enrich_stored(
    store: &mut Store,
    after: i64,
    limit: usize,
) -> Result<Option<(i64, usize)>, lodestar_store::Error> {
    loop {
        match enrich_stored_with(store, after, limit, &Backfill::default())? {
            None => return Ok(None),
            // The rules changed under the batch: do it again.
            Some(b) if b.rejected => continue,
            Some(b) if b.tripped => return Err(lodestar_store::Error::Invalid(BREAKER)),
            Some(b) => return Ok(Some((b.last, b.enriched))),
        }
    }
}

/// What background enrichment applies besides detection (§20.9).
#[derive(Debug, Clone, Copy, Default)]
pub struct Backfill<'a> {
    /// Your classification rules, and the filter that judges a torrent
    /// they (or its own correction) relabel adult.
    pub filter: Option<&'a Handle>,
    /// Seals the name of a torrent that judgement quarantines.
    pub sealer: Option<&'a Sealer>,
    /// How long such a quarantine lasts.
    pub quarantine_secs: i64,
    /// The sources whose every find is adult: a torrent one of them found
    /// is classified as with an Is adult correction, unless its own
    /// correction says Not adult ([`crate::source_adult`]).
    pub adult: crate::source_adult::AdultSources,
}

/// One batch of background enrichment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Backfilled {
    /// The last id looked at: the next batch starts after it.
    pub last: i64,
    pub enriched: usize,
    /// Swarm hashes of torrents relabelled adult and then held back
    /// (dropped or quarantined): intake must refuse them now.
    pub held: Vec<[u8; 20]>,
    /// The classification rules changed during the batch, so nothing was
    /// written: run it again from the same id.
    pub rejected: bool,
    /// Most of the batch couldn't be judged ([`BREAKER`]): only the core's
    /// own holds on the rest of it were written.
    pub tripped: bool,
}

/// [`enrich_stored`] with your classification rules and corrections. A
/// torrent's own correction wins over a rule. A torrent that becomes
/// adult (by them or a newer parser) is judged as adult too, and its
/// decision applied as at ingest, in the same transaction (§20.9).
/// Without a filter, Is adult corrections and rules don't apply. Nothing
/// is written if the rules changed during the batch.
pub fn enrich_stored_with(
    store: &mut Store,
    after: i64,
    limit: usize,
    ctx: &Backfill<'_>,
) -> Result<Option<Backfilled>, lodestar_store::Error> {
    enrich_stored_marking(store, after, limit, ctx, &|_, _| {})
}

/// [`enrich_stored_with`], calling `mark` with the swarm hashes the batch
/// will hold just before its store write, so intake can refuse them from
/// before the commit (`2026-10-31-B-held-precommit.md`).
pub fn enrich_stored_marking(
    store: &mut Store,
    after: i64,
    limit: usize,
    ctx: &Backfill<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
) -> Result<Option<Backfilled>, lodestar_store::Error> {
    // The generation first, then the rules: rules read after a change
    // are never older than the generation they're written under.
    let generation = store.class_gen()?;
    let engine = ctx.filter.map(Handle::current);
    let ids = store.unenriched(after, ENRICHMENT_VERSION, limit)?;
    let Some(&last) = ids.last() else {
        return Ok(None);
    };
    let done = enrich_ids(store, generation, engine.as_deref(), &ids, ctx, mark)?;
    Ok(Some(Backfilled {
        // Rejected: the same batch again.
        last: if done.rejected { after } else { last },
        ..done
    }))
}

/// Classifies stored torrents `ids` again under generation `generation`,
/// as the backfill does, and writes them in one transaction. `last` is
/// left 0 for the caller to set.
///
/// One whose classifying or judging panics (a bug) doesn't stop the rest:
/// - **The core has passed it** ([`core_passed`]): it stays stored as it's
///   classified now, and a later pass tries again.
/// - **It hasn't:** held as one that can't be judged.
/// - **Most of the batch does it** (the core re-judge's breaker,
///   [`BREAKER`]): the classifier is at fault, not the torrents. Only the
///   core's own holds on the others are written ([`Backfilled::tripped`]),
///   and the caller tries again after a wait.
fn enrich_ids(
    store: &mut Store,
    generation: i64,
    engine: Option<&lodestar_filter::Engine>,
    ids: &[i64],
    ctx: &Backfill<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
) -> Result<Backfilled, lodestar_store::Error> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let mut batch = Vec::with_capacity(ids.len());
    let mut refilings = Vec::new();
    let mut crashed = Vec::new();
    for &id in ids {
        let one = crate::caught::unwound(|| {
            #[cfg(test)]
            tests::panic_on(id);
            #[cfg(test)]
            crate::caught::tests::crash(store, "backfill_row");
            let (Some(row), Some(tree)) = (store.torrent_any(id)?, stored_files(store, id)?) else {
                return Ok::<_, lodestar_store::Error>(None);
            };
            let own = store.correction(id)?.map(correction).unwrap_or_default();
            // An always-adult source among its finders: Is adult, unless
            // your own correction says otherwise.
            let own = crate::source_adult::correction(own, row.sources, ctx.adult);
            let was_adult = store.content_type(id)? == Some(ContentType::Adult.code());
            let files = file_infos(
                &tree.files,
                tree.encoding,
                lodestar_store::hold_sig::layout(row.piece_len, row.flags),
            );
            // Judged as adult in its other views too, on its own class.
            let other = crate::readings::Other::of(
                &row.name,
                &files,
                store.legacy_encoding(id, tree.encoding)?,
            );
            // Judged as adult whatever your correction says.
            let source_adult = ctx.adult.any(row.sources);
            let r = reclassify_row_views(
                &row,
                &files,
                &other,
                own,
                source_adult,
                was_adult,
                engine,
                now,
            );
            let refilings = r.refilings(&row, ctx.sealer);
            // A stored enrichment match pins the adult kind (ENR-1): a
            // newer parser keeps it.
            let enriched = match with_match(store, &row, &files, own, &r)? {
                Some(e) => e,
                None => r.enriched,
            };
            // A stored identification resolves an ambiguous title (ENR-10).
            let enriched = crate::identify::with_identified(store, &row, &r.class, enriched)?;
            Ok(Some((enriched, refilings)))
        });
        match one {
            Ok(one) => {
                if let Some((enriched, refiled)) = one? {
                    batch.push((id, enriched));
                    refilings.extend(refiled);
                }
            }
            Err(_) => crashed.push(id),
        }
    }
    if !crashed.is_empty() {
        crate::caught::crashed("stored");
    }
    let tripped = mostly(crashed.len(), batch.len() + crashed.len());
    if tripped {
        batch.clear();
        refilings.retain(|r| r.held.is_some() && core_rule(&r.rule));
    } else if let Some(engine) = engine.filter(|_| !crashed.is_empty()) {
        // Without a filter there's nothing to hold them by: left as they are.
        let due = store.core_rejudge_due(CORE_VERSION)?;
        let core = core_alone(engine);
        for id in crashed {
            let passed = crate::caught::unwound(|| core_passed(store, id, engine, &core, due, ctx));
            match passed.unwrap_or(Ok(Passed::No)) {
                Ok(Passed::Yes) => {}
                Ok(Passed::Held(refiling)) => refilings.push(*refiling),
                Err(e) if !row_level(&e) => return Err(e),
                // Held by its hashes as stored, as the core re-judge holds
                // one.
                Ok(Passed::No) | Err(_) => {
                    if let Row::Judged(refiled, _) = unread(store, id, engine)? {
                        refilings.extend(refiled);
                    }
                }
            }
        }
    }
    let refiled: Vec<_> = refilings
        .iter()
        .map(|r| r.refiled(now, now + ctx.quarantine_secs))
        .collect();
    let held: Vec<[u8; 20]> = refilings
        .iter()
        .filter(|r| r.held.is_some())
        .flat_map(|r| r.hashes.iter().copied())
        .collect();
    if !held.is_empty() {
        mark(store, &held);
    }
    let Some(enriched) = store.set_enrichments_at(generation, &batch, &refiled)? else {
        return Ok(Backfilled {
            rejected: true,
            ..Backfilled::default()
        });
    };
    Ok(Backfilled {
        last: 0,
        enriched,
        held,
        rejected: false,
        tripped,
    })
}

/// Whether `rule` is the core's (the floor's among them).
fn core_rule(rule: &str) -> bool {
    rule.starts_with("CS-")
}

/// `engine` with its core alone: none of your rules, packs or lists.
fn core_alone(engine: &lodestar_filter::Engine) -> lodestar_filter::Engine {
    let mut core = engine.clone();
    core.rules = Default::default();
    core.packs = Default::default();
    core.lists = Vec::new();
    core
}

/// Whether a stored torrent the backfill can't judge can stay as it is.
enum Passed {
    Yes,
    No,
    /// The core holds it, read as Adult.
    Held(Box<Refiling>),
}

/// Whether today's core has judged stored torrent `id` as it would be now,
/// so it can stay as it is when the backfill can't judge it. `due`: the core
/// re-judge due, if any ([`Store::core_rejudge_due`]).
///
/// Not when that re-judge would reach it, when it waits to be judged, or
/// when it isn't stored as adult and may have to be judged as adult for the
/// first time: by your correction, its sources, or a classification rule.
/// Today's classifier might read it as adult too, which can't be told: so
/// `core` judges it as Adult first, without classifying it.
fn core_passed(
    store: &mut Store,
    id: i64,
    engine: &lodestar_filter::Engine,
    core: &lodestar_filter::Engine,
    due: Option<lodestar_store::CorePass>,
    ctx: &Backfill<'_>,
) -> Result<Passed, lodestar_store::Error> {
    #[cfg(test)]
    tests::panic_passing(id);
    if due.is_some_and(|pass| id > pass.start) {
        return Ok(Passed::No);
    }
    let Fetched::Read(read) = read_row(store, id, 0, ctx)? else {
        return Ok(Passed::No);
    };
    let row = &read.row;
    if row.flags & lodestar_store::flags::UNSERVED != 0 {
        return Ok(Passed::No);
    }
    let own = store.correction(id)?.map(correction).unwrap_or_default();
    let as_adult = own.adult == Some(true) || ctx.adult.any(row.sources) || engine.reads_adult();
    if as_adult && store.content_type(id)? != Some(ContentType::Adult.code()) {
        return Ok(Passed::No);
    }
    let mut hashes: Vec<[u8; 20]> = vec![row.info_hash.0];
    hashes.extend(row.info_hash_v2.map(|h| h.truncated().0));
    hashes.extend(&read.partners);
    let item = lodestar_filter::Item {
        hashes: &hashes,
        name: &row.name,
        files: &read.files,
        content_type: ContentType::Adult,
    };
    let now = crate::unix_now();
    let other = crate::readings::Other::of(&row.name, &read.files, read.legacy);
    let v = core.judge(&item, None, now);
    let v = other.heaviest(core, &item, v, |view| core.judge(view, None, now));
    Ok(match v.decision {
        Some(d) => match Refiling::new(row, &d, ctx.sealer) {
            r if r.held.is_some() => Passed::Held(Box::new(r)),
            _ => Passed::Yes,
        },
        None => Passed::Yes,
    })
}

/// Classifies again, at once, the stored torrents among `ids` that an
/// always-adult source has just found and that aren't stored as adult
/// yet (X-source-adult): Is adult unless your own correction says Not
/// adult, and judged as adult as at ingest whatever it says, in one
/// transaction. The rest are
/// left alone. When the rules changed under it, nothing is written and
/// the torrents are marked for the backfill instead, which applies the
/// same correction (`rejected` is set: the caller starts that pass).
pub fn adult_by_source(
    store: &mut Store,
    ids: &[i64],
    ctx: &Backfill<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
) -> Result<Backfilled, lodestar_store::Error> {
    if ctx.adult.is_empty() || ids.is_empty() {
        return Ok(Backfilled::default());
    }
    let generation = store.class_gen()?;
    let engine = ctx.filter.map(Handle::current);
    let mut due = Vec::new();
    for &id in ids {
        if due.contains(&id) || store.content_type(id)? == Some(ContentType::Adult.code()) {
            continue;
        }
        let Some(row) = store.torrent_any(id)? else {
            continue;
        };
        // Your Not adult correction keeps its classification, but it's
        // judged as adult all the same.
        if ctx.adult.any(row.sources) {
            due.push(id);
        }
    }
    if due.is_empty() {
        return Ok(Backfilled::default());
    }
    let done = enrich_ids(store, generation, engine.as_deref(), &due, ctx, mark)?;
    if done.rejected {
        store.mark_unenriched(&due)?;
    }
    if done.tripped {
        // The caller leaves them to the backfill.
        return Err(lodestar_store::Error::Invalid(BREAKER));
    }
    Ok(done)
}

/// Whether stored torrent `id` holds an identification that could resolve
/// its title ([`crate::identify::stored_title`]).
fn identified(store: &Store, id: i64) -> Result<bool, lodestar_store::Error> {
    let Some(row) = store.torrent_any(id)? else {
        return Ok(false);
    };
    // Only an ambiguous name is resolved: the rest needn't be marked.
    let ambiguous = store
        .enrichment(id)?
        .is_some_and(|e| lodestar_classify::Record::decode(&e.data).is_ok_and(|r| r.ambiguous));
    Ok(ambiguous && crate::identify::stored_title(store, id, row.sources)?.is_some())
}

/// The enrichment match an adult-enrichment section gives classification
/// (ENR-6's [`EnrichmentMatch`]): the kind the service reports. A section
/// without a kind pins nothing.
pub fn match_of(a: &AdultEnrichment) -> Option<EnrichmentMatch> {
    let kind = match a.kind? {
        AdultKind::Scene => MatchKind::Scene,
        AdultKind::Movie => MatchKind::Movie,
        AdultKind::Vr => MatchKind::Vr,
    };
    Some(EnrichmentMatch::new(kind))
}

/// The enrichment match stored on torrent `id`: the first, by source, of
/// its claims' adult sections that names a kind. `unverified::ingest`
/// keeps a section only from an enrichment source (`Ctx::enrichers`,
/// ENR-1b), only on a stored torrent and never through a private source.
pub fn stored_match(
    store: &Store,
    id: i64,
) -> Result<Option<EnrichmentMatch>, lodestar_store::Error> {
    Ok(store
        .torrent_claims(id)?
        .iter()
        .filter_map(|c| c.claims.as_ref()?.adult.as_ref())
        .find_map(match_of))
}

/// `r`'s enrichment with the torrent's stored match applied through
/// ENR-6's entry point ([`classify_enriched`]), when `r` is adult and its
/// claims hold one; `None` otherwise. Only the adult kind and confidence
/// can change: a match never makes an item adult here, never un-adults
/// one, and filtering never judges this result (§20.7).
fn with_match(
    store: &Store,
    row: &TorrentRow,
    files: &[FileInfo],
    own: Correction,
    r: &Reclassified,
) -> Result<Option<Enriched>, lodestar_store::Error> {
    if r.class.content_type != ContentType::Adult {
        return Ok(None);
    }
    let Some(m) = stored_match(store, row.id)? else {
        return Ok(None);
    };
    // The correction (or rule, or always-adult source) that made it adult,
    // so its confidence stays 100; else detection's, with the match.
    let fix = Correction {
        adult: (own.adult == Some(true) || r.relabelled).then_some(true),
        not_junk: own.not_junk,
    };
    Ok(Some(enriched_of(&classify_enriched(
        &row.name,
        files,
        fix,
        Some(m),
    ))))
}

/// Marks for the backfill those of the stored torrents `ids` whose claims
/// hold an adult-enrichment section or an identification (ENR-10), so
/// their match or resolved title is applied again.
/// For a commit that rewrote a torrent's classification without reading
/// its claims: a partial import's upgrade writes prepare's record, which
/// knows no match (ENR-1b). Returns the ids marked.
pub fn mark_matched(store: &mut Store, ids: &[i64]) -> Result<Vec<i64>, lodestar_store::Error> {
    let mut marked = Vec::new();
    for &id in ids {
        if marked.contains(&id) {
            continue;
        }
        // The claims that can shape a record, as the purge judges them
        // (`Claims::shapes_the_record`); then whether they do for this one.
        let shaped = store
            .torrent_claims(id)?
            .iter()
            .any(|c| c.claims.as_ref().is_some_and(|c| c.shapes_the_record()));
        if shaped && (stored_match(store, id)?.is_some() || identified(store, id)?) {
            marked.push(id);
        }
    }
    if !marked.is_empty() {
        store.mark_unenriched(&marked)?;
    }
    Ok(marked)
}

/// A classification in the form the store keeps.
fn enriched_of(c: &Classification) -> Enriched {
    Enriched {
        version: ENRICHMENT_VERSION,
        content_type: c.content_type.code(),
        junk_score: c.junk.score,
        comp: c.composition.encode(),
        data: Record::new(c).encode(),
    }
}

/// What [`apply_matches`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Matched {
    /// Torrents classified again with their match.
    pub classified: usize,
    /// Torrents marked for the backfill instead: one not stored as adult
    /// yet (becoming adult needs the backfill's judgement and holds), or
    /// a batch the classification rules moved under.
    pub deferred: Vec<i64>,
}

/// Classifies again, at once, the stored torrents among `ids` that just
/// gained an enrichment match (ENR-1), so the match pins their adult kind.
///
/// Only a torrent stored as adult is classified here: classifying it
/// again can't make it adult, so nothing new needs judging or holding,
/// and the write holds nothing. Any other is marked for the backfill,
/// which judges and holds as usual. A torrent whose classification is no
/// longer adult (your Not adult correction or rule since), or whose
/// claims no longer hold a match, is left alone. When the rules changed
/// under the batch, it's all marked for the backfill instead.
pub fn apply_matches(
    store: &mut Store,
    ids: &[i64],
    filter: &Handle,
    adult: AdultSources,
    now: i64,
) -> Result<Matched, lodestar_store::Error> {
    // The generation first, then the rules (as the backfill reads them):
    // rules read after a change are never older than the generation they're
    // written under, so a write can't clear a mark a rules change set.
    let generation = store.class_gen()?;
    #[cfg(test)]
    if let Some(between) = tests::BETWEEN_READS.with(|b| b.borrow_mut().take()) {
        between(store);
    }
    let engine = filter.current();
    let engine = &*engine;
    let mut batch: Vec<(i64, Enriched)> = Vec::new();
    let mut deferred = Vec::new();
    for &id in ids {
        if batch.iter().any(|(b, _)| *b == id) || deferred.contains(&id) {
            continue;
        }
        let (Some(row), Some(tree)) = (store.torrent_any(id)?, stored_files(store, id)?) else {
            continue;
        };
        if store.content_type(id)? != Some(ContentType::Adult.code()) {
            deferred.push(id);
            continue;
        }
        let own = store.correction(id)?.map(correction).unwrap_or_default();
        let own = crate::source_adult::correction(own, row.sources, adult);
        let files = file_infos(
            &tree.files,
            tree.encoding,
            lodestar_store::hold_sig::layout(row.piece_len, row.flags),
        );
        // Stored as adult, so it's judged as adult already: nothing to hold.
        let r = reclassify_row(&row, &files, own, true, Some(engine), now);
        if let Some(e) = with_match(store, &row, &files, own, &r)? {
            batch.push((
                id,
                crate::identify::with_identified(store, &row, &r.class, e)?,
            ));
        }
    }
    if !deferred.is_empty() {
        store.mark_unenriched(&deferred)?;
    }
    if batch.is_empty() {
        return Ok(Matched {
            classified: 0,
            deferred,
        });
    }
    match store.set_enrichments_at(generation, &batch, &[])? {
        Some(classified) => Ok(Matched {
            classified,
            deferred,
        }),
        None => {
            let ids: Vec<i64> = batch.iter().map(|(id, _)| *id).collect();
            store.mark_unenriched(&ids)?;
            deferred.extend(ids);
            Ok(Matched {
                classified: 0,
                deferred,
            })
        }
    }
}

/// One batch of the import-candidate refile sweep
/// (`docs/decisions/2026-10-31-B-import-refile.md`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CandidatesRefiled {
    /// The last candidate id looked at: the next batch starts after it.
    pub last: i64,
    /// Candidates a rule now holds back, removed and counted.
    pub held: usize,
    /// Their swarm hashes: what intake asks the store about again, which
    /// may hold any of them or none.
    pub hashes: Vec<[u8; 20]>,
    /// The engine changed during the batch, so nothing was written: start
    /// the sweep again under the new rules.
    pub rejected: bool,
    /// Most of the batch couldn't be judged ([`BREAKER`]): only the core's
    /// own holds on the rest of it were written.
    pub tripped: bool,
}

/// Judges up to `limit` waiting import candidates after `after` (by id)
/// with the current engine, as an import judges a candidate (the hash
/// lists, then its name with your classification rules), and holds back
/// those a drop or quarantine decision now matches (§20.3, §20.9). Other
/// decisions change nothing: a candidate has no marks, and it's judged
/// again in full if it's ever stored. `None` when none are left.
///
/// `version` is the engine version the sweep runs under; the batch is
/// judged with the engine only when it's still that version, and its
/// write is refused if the engine moves on before it commits.
///
/// One whose judging panics (a bug) is held as one that can't be judged. When
/// most of the batch does it ([`BREAKER`]), only the core's own holds on the
/// others are written ([`CandidatesRefiled::tripped`]), and the caller tries
/// again after a wait.
pub fn refile_candidates(
    store: &mut Store,
    handle: &Handle,
    version: u64,
    after: i64,
    limit: usize,
    ctx: &Backfill<'_>,
) -> Result<Option<CandidatesRefiled>, lodestar_store::Error> {
    refile_candidates_marking(store, handle, version, after, limit, ctx, &|_, _| {})
}

/// [`refile_candidates`], calling `mark` with the swarm hashes the batch
/// will hold just before its store write (`2026-10-31-B-held-precommit.md`).
pub fn refile_candidates_marking(
    store: &mut Store,
    handle: &Handle,
    version: u64,
    after: i64,
    limit: usize,
    ctx: &Backfill<'_>,
    mark: &dyn Fn(&Store, &[[u8; 20]]),
) -> Result<Option<CandidatesRefiled>, lodestar_store::Error> {
    let rejected = || {
        Ok(Some(CandidatesRefiled {
            last: after,
            rejected: true,
            ..CandidatesRefiled::default()
        }))
    };
    let engine = handle.current();
    if engine.version != version {
        return rejected();
    }
    let page = store.waiting_candidates(after, limit)?;
    let Some(last) = page.last().map(|c| c.id) else {
        return Ok(None);
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let mut held: Vec<CandidateHold> = Vec::new();
    let core = std::cell::OnceCell::new();
    let mut judged = Vec::with_capacity(page.len());
    for c in &page {
        let one = crate::caught::unwound(|| {
            #[cfg(test)]
            crate::caught::tests::crash(store, "candidate_row");
            judge_candidate(&engine, c, ctx.sealer, now)
        });
        judged.push((c, one.ok()));
    }
    let mut crashes = judged.iter().filter(|(_, one)| one.is_none()).count();
    let tripped = mostly(crashes, page.len());
    for (c, one) in judged {
        let one = match one {
            Some(one) if tripped => one.filter(|h| core_rule(&h.rule)),
            Some(one) => one,
            None if tripped => None,
            None => cannot_judge(&engine, c),
        };
        let Some(mut h) = one else {
            continue;
        };
        // A rule of yours, a pack or a list is named: whether the core
        // holds it too, where a torrent it reaches is stored.
        if !core_rule(&h.rule) && store.stored_under(&h.hashes)? {
            let core = core.get_or_init(|| core_alone(&engine));
            let beneath = crate::caught::unwound(|| {
                #[cfg(test)]
                tests::panic_beneath();
                judge_candidate(core, c, None, now)
            });
            crashes += usize::from(beneath.is_err());
            h.core_beneath = beneath.map_or(true, |b| b.is_some_and(|b| core_rule(&b.rule)));
        }
        held.push(h);
    }
    if crashes > 0 {
        crate::caught::crashed("candidate");
    }
    let refiled: Vec<_> = held
        .iter()
        .map(|h| lodestar_store::import::RefiledCandidate {
            id: h.id,
            core_beneath: h.core_beneath,
            filtered: lodestar_store::Filtered {
                hashes: &h.hashes,
                rule: &h.rule,
                action: h.action | lodestar_store::LISTED,
                held: Some(h.held),
                sealed: h.sealed.as_deref(),
                evidence: &h.evidence,
                at: now,
                expires_at: now + ctx.quarantine_secs,
                adult_hold: h.adult_hold,
            },
        })
        .collect();
    let written = if refiled.is_empty() {
        Some(Vec::new())
    } else {
        let marked: Vec<[u8; 20]> = held.iter().flat_map(|h| h.hashes.iter().copied()).collect();
        mark(store, &marked);
        store.refile_import_candidates(&refiled, now, || handle.current().version == version)?
    };
    let Some(ids) = written else {
        return rejected();
    };
    // Only the candidates the store held back: one already gone has no
    // hold behind it for intake to honour.
    let hashes = held
        .into_iter()
        .filter(|h| ids.contains(&h.id))
        .flat_map(|h| h.hashes)
        .collect();
    Ok(Some(CandidatesRefiled {
        last,
        held: ids.len(),
        hashes,
        rejected: false,
        tripped,
    }))
}

/// A candidate's hold, owned until the batch is written. No name in the
/// clear: only the sealed one, for quarantine.
struct CandidateHold {
    id: i64,
    hashes: Vec<[u8; 20]>,
    core_beneath: bool,
    rule: String,
    action: u8,
    held: lodestar_store::Held,
    sealed: Option<Vec<u8>>,
    evidence: Vec<u8>,
    adult_hold: bool,
}

/// What the engine makes of one waiting candidate: the judgement the
/// import driver makes too (`lodestar_filter::reclassify::judge_candidate`),
/// kept only when it drops or quarantines.
fn judge_candidate(
    engine: &lodestar_filter::Engine,
    c: &lodestar_store::import::WaitingCandidate,
    sealer: Option<&Sealer>,
    now: i64,
) -> Option<CandidateHold> {
    use lodestar_filter::reclassify::{Candidate, adult_hold, judge_candidate};
    #[cfg(test)]
    tests::panic_on(c.id);
    let name = c
        .name
        .as_deref()
        .map(String::from_utf8_lossy)
        .unwrap_or_default();
    let base = Candidate {
        hash: c.hash.0,
        hash_v2: c.hash_v2.map(|h| h.0),
        name: "",
        size: c.size,
        source_at: c.source_at,
    };
    let j = judge_candidate(
        engine,
        Candidate {
            name: &name,
            ..base
        },
        now,
    );
    // Judged in each of its name's readings too; what its rules change is
    // the kept reading's.
    let raw = c.name.as_deref().unwrap_or_default();
    let verdict =
        lodestar_filter::readings::heaviest_of_bytes(engine, raw, &name, j.verdict, |n| {
            judge_candidate(engine, Candidate { name: n, ..base }, now).verdict
        });
    // Held by the Adult-only core only because your rule made it adult: a
    // tombstone when the quarantine ends (§20.9).
    let adult = |d: &lodestar_filter::Decision| j.fix == Some(true) && adult_hold(d);
    hold_of(c, j.hashes, verdict.decision?, &name, sealer, adult)
}

/// Candidate `c` held because its judging panicked (a bug), as what can't
/// be judged is. Its name isn't kept, sealed or not.
fn cannot_judge(
    engine: &lodestar_filter::Engine,
    c: &lodestar_store::import::WaitingCandidate,
) -> Option<CandidateHold> {
    let hashes = c.hashes();
    let d = crate::caught::cannot_judge(engine, &hashes).decision?;
    hold_of(c, hashes, d, "", None, |_| false)
}

/// `d` as `c`'s hold, when it drops or quarantines.
fn hold_of(
    c: &lodestar_store::import::WaitingCandidate,
    hashes: Vec<[u8; 20]>,
    d: lodestar_filter::Decision,
    name: &str,
    sealer: Option<&Sealer>,
    adult_hold: impl FnOnce(&lodestar_filter::Decision) -> bool,
) -> Option<CandidateHold> {
    use lodestar_filter::Action;
    let held = match d.action {
        Action::Drop => lodestar_store::Held::Tombstone,
        Action::Quarantine => lodestar_store::Held::Quarantine,
        _ => return None,
    };
    let sealed = (held == lodestar_store::Held::Quarantine)
        .then(|| sealer.and_then(|s| s.seal(name).ok()))
        .flatten();
    Some(CandidateHold {
        id: c.id,
        hashes,
        core_beneath: false,
        rule: d.rule.id(),
        action: d.action.code(),
        held,
        sealed,
        evidence: d.evidence_codes(),
        adult_hold: adult_hold(&d),
    })
}

pub use lodestar_filter::reclassify::rule_fix;

/// The stored enrichment with a classification rule's fix (or detection's
/// own when `None`).
pub fn enrich_with_rule(name: &str, files: &[FileInfo], fix: Option<bool>) -> Enriched {
    let c = Correction {
        adult: fix,
        not_junk: false,
    };
    enrich_corrected(name, files, c).0
}

/// A stored correction as the classifier takes it.
pub fn correction(c: lodestar_store::ClassCorrection) -> Correction {
    Correction {
        adult: c.adult,
        not_junk: c.not_junk,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lodestar_classify::{ContentType, Record};
    use lodestar_metainfo::FileAttrs;

    type Between = Box<dyn FnOnce(&mut Store)>;

    pub(super) fn panic_on(id: i64) {
        PANICS_ON.with(|p| assert!(!p.borrow().contains(&id), "injected"));
    }

    pub(super) fn panic_beneath() {
        assert!(!PANICS_BENEATH.with(|p| p.get()), "injected");
    }

    /// Asking whether the core has passed this one panics.
    pub(super) fn panic_passing(id: i64) {
        assert!(PANICS_PASSING.with(|p| p.get()) != Some(id), "injected");
    }

    thread_local! {
        static PANICS_PASSING: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
        /// Looking for a core hold beneath another rule's panics.
        static PANICS_BENEATH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// The torrents or candidates whose judging panics.
        static PANICS_ON: std::cell::RefCell<Vec<i64>> =
            const { std::cell::RefCell::new(Vec::new()) };
        /// Runs once inside `apply_matches`, between its generation read
        /// and its rules read: the race the order closes.
        pub(super) static BETWEEN_READS: std::cell::RefCell<Option<Between>> =
            const { std::cell::RefCell::new(None) };
    }

    /// A file list the store refuses reads as none for a walking reader,
    /// so the walk carries on; a readable one reads as it is.
    /// The refile sweep judges a waiting candidate whose name bytes aren't
    /// UTF-8 as read in each candidate legacy encoding too: a rule that
    /// matches only such a reading holds it.
    #[test]
    fn a_candidate_is_judged_in_every_reading() {
        use lodestar_store::StoreConfig;
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let c = lodestar_store::import::WaitingCandidate {
            id: 1,
            hash: lodestar_metainfo::InfoHash([7; 20]),
            hash_v2: None,
            name: Some(b"Caf\xe9".to_vec()),
            size: Some(1 << 20),
            source_at: None,
        };
        let held = |store: &Store| {
            let filter = crate::default_filter();
            let rules = crate::StoreFilter::read(store).unwrap();
            assert!(crate::load_filter(&filter, &rules).is_empty());
            judge_candidate(&filter.current(), &c, None, 0).map(|h| h.held)
        };
        assert_eq!(held(&store), None);
        store
            .add_rule(
                "caf\u{e9}",
                lodestar_filter::Action::Drop.code(),
                None,
                None,
            )
            .unwrap();
        assert_eq!(held(&store), Some(lodestar_store::Held::Tombstone));
    }

    fn panicking<T>(ids: &[i64], f: impl FnOnce() -> T) -> T {
        PANICS_ON.with(|p| p.replace(ids.to_vec()));
        let out = f();
        PANICS_ON.with(|p| p.take());
        out
    }

    const CORE: &str = "Rolea Lexa clip";

    /// A filter whose core matches [`CORE`], by made-up terms.
    fn core_filter() -> Handle {
        use lodestar_filter::{Core, CsList, Engine, Lists, Switches, TermSet};
        let lists = Lists {
            sexual: TermSet::of(&["lexa"]),
            child_roles: TermSet::of(&["rolea"]),
            codes: TermSet::of(&["codex"]),
        };
        let core = Core::new(lists, CsList::default(), Switches::default());
        Handle::new(Engine::new(core))
    }

    /// A store with one torrent of each name, all found by source 0.
    fn library<'a>(names: impl IntoIterator<Item = &'a str>) -> (Store, Vec<i64>) {
        use lodestar_bencode::{OwnedValue, to_vec};
        let mut store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        crate::core_rejudge::seed_if_empty(&mut store).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let mut ids = Vec::new();
        for (n, name) in names.into_iter().enumerate() {
            let raw = to_vec(&OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(1 << 30)),
                    (b"name".to_vec(), OwnedValue::Bytes(name.into())),
                    (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![n as u8; 20])),
                ]
                .into_iter()
                .collect(),
            ));
            let info = lodestar_metainfo::Info::parse(&raw).unwrap();
            let put = store.insert(&[lodestar_store::NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 0,
                metadata_at: 0,
                extra_flags: 0,
                source: dht,
            }]);
            ids.push(put.unwrap()[0].id());
        }
        (store, ids)
    }

    /// When most of a batch can't be judged, none of it is held for that:
    /// the core's own holds on the rest are written, and the batch fails to
    /// be tried again. Judged again without the panic, it goes through.
    #[test]
    fn a_batch_that_mostly_panics_holds_only_core_hits() {
        const N: usize = 40;
        let names: Vec<&str> = (0..N)
            .map(|i| if i == 39 { CORE } else { "Garden Tour" })
            .collect();
        let (mut store, ids) = library(names);
        let filter = core_filter();
        // Every one is judged as adult for the first time.
        let ctx = Backfill {
            filter: Some(&filter),
            quarantine_secs: 86_400,
            adult: AdultSources(1),
            ..Backfill::default()
        };
        let (failed, logged) = crate::caught::tests::logged(|| {
            panicking(&ids[..30], || enrich_stored_with(&mut store, 0, 256, &ctx))
        });
        assert!(failed.unwrap().unwrap().tripped);
        assert_eq!(logged, 1);
        let stored = |s: &Store| {
            ids.iter()
                .filter(|id| s.torrent_any(**id).unwrap().is_some())
                .count()
        };
        assert_eq!(stored(&store), N - 1);
        assert!(store.torrent_any(ids[39]).unwrap().is_none());
        let left = |s: &Store| s.unenriched(0, ENRICHMENT_VERSION, 256).unwrap().len();
        assert_eq!(left(&store), N - 1, "nothing is written for the rest");
        let b = enrich_stored_with(&mut store, 0, 256, &ctx)
            .unwrap()
            .unwrap();
        assert_eq!((b.enriched, b.held.len()), (N - 1, 0));
        assert_eq!((stored(&store), left(&store)), (N - 1, 0));
    }

    /// One the backfill can't judge stays as it's classified when today's
    /// core has judged it as it would be now, and is held otherwise.
    #[test]
    fn one_the_core_has_passed_stays() {
        use lodestar_store::ClassCorrection;
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Case {
            Passed,
            AfterTheMark,
            OlderCore,
            Waiting,
            YourCorrection,
            AdultSource,
            AdultRule,
            StoredAdult,
            /// Asking panics too.
            Panics,
        }
        use Case::*;
        for case in [
            Passed,
            AfterTheMark,
            OlderCore,
            Waiting,
            YourCorrection,
            AdultSource,
            AdultRule,
            StoredAdult,
            Panics,
        ] {
            let (mut store, ids) = library(["Garden Tour", "Garden Walk"]);
            let id = ids[0];
            let filter = crate::default_filter();
            let mut ctx = Backfill {
                filter: Some(&filter),
                quarantine_secs: 86_400,
                ..Backfill::default()
            };
            enrich_stored_with(&mut store, 0, 10, &ctx).unwrap();
            if case != AfterTheMark {
                crate::core_rejudge::note_judged(&mut store).unwrap();
            }
            let set = |s: &mut Store, sql: &str| {
                assert_eq!(s.connection().execute(sql, [id]).unwrap(), 1, "{case:?}");
            };
            let is_adult = ClassCorrection {
                adult: Some(true),
                not_junk: false,
            };
            match case {
                Passed | AfterTheMark | Panics => {}
                OlderCore => set(
                    &mut store,
                    "UPDATE settings SET value = value - 1
                     WHERE key = 'filter.core.judged' AND ?1 > 0",
                ),
                Waiting => {
                    let flag = lodestar_store::flags::LIST_PENDING;
                    set(
                        &mut store,
                        &format!("UPDATE torrents SET flags = flags | {flag} WHERE id = ?1"),
                    );
                }
                YourCorrection => {
                    assert!(store.set_correction(id, is_adult).unwrap());
                }
                AdultSource => ctx.adult = AdultSources(1),
                AdultRule => filter.update_engine(|e| {
                    assert!(
                        e.load_class_rules(&[(1, "nowhere".into(), true)])
                            .is_empty()
                    );
                }),
                StoredAdult => {
                    assert!(store.set_correction(id, is_adult).unwrap());
                    let adult = ContentType::Adult.code();
                    set(
                        &mut store,
                        &format!("UPDATE torrents SET content_type = {adult} WHERE id = ?1"),
                    );
                }
            }
            store.mark_unenriched(&ids).unwrap();
            let was = store.content_type(id).unwrap();
            PANICS_PASSING.with(|p| p.set((case == Panics).then_some(id)));
            let b = panicking(&[id], || enrich_stored_with(&mut store, 0, 10, &ctx));
            PANICS_PASSING.with(|p| p.set(None));
            let b = b.unwrap().unwrap();
            let stays = matches!(case, Passed | StoredAdult);
            assert_eq!(b.held.is_empty(), stays, "{case:?}");
            assert_eq!(store.torrent_any(id).unwrap().is_some(), stays, "{case:?}");
            if stays {
                assert_eq!(store.content_type(id).unwrap(), was, "{case:?}");
                let left = store.unenriched(0, ENRICHMENT_VERSION, 10).unwrap();
                assert_eq!(left, [id], "{case:?}: tried again later");
            }
            assert!(store.torrent_any(ids[1]).unwrap().is_some());
        }
    }

    /// One stored as not adult that today's classifier reads as adult isn't
    /// left when the backfill can't judge it: the core reads it as Adult
    /// first, and holds it as it would have.
    #[test]
    fn one_a_newer_classifier_reads_as_adult_is_held() {
        // A child role and a sexual term too far apart for the core's
        // general window, inside its adult one.
        let name = "Rolea one two three four five six seven eight nine Lexa XXX 1080p";
        for panics in [false, true] {
            let (mut store, ids) = library([name, "Garden Tour"]);
            let filter = core_filter();
            crate::core_rejudge::note_judged(&mut store).unwrap();
            assert_eq!(store.core_rejudge_due(CORE_VERSION).unwrap(), None);
            let not_adult = "UPDATE torrents SET content_type = 0 WHERE id = ?1";
            store.connection().execute(not_adult, [ids[0]]).unwrap();
            let ctx = Backfill {
                filter: Some(&filter),
                quarantine_secs: 86_400,
                ..Backfill::default()
            };
            let on = if panics { &ids[..] } else { &[] };
            let b = panicking(on, || enrich_stored_with(&mut store, 0, 10, &ctx));
            assert_eq!(b.unwrap().unwrap().held.len(), 1, "{panics}");
            let hash: Vec<u8> = store
                .connection()
                .query_row(
                    "SELECT hash FROM quarantine WHERE rule = 'CS-5a'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(hash.len(), 20);
            assert!(store.torrent_any(ids[0]).unwrap().is_none(), "{panics}");
            assert!(store.torrent_any(ids[1]).unwrap().is_some(), "{panics}");
        }
    }

    /// The hash of the `n`th of [`waiting`]'s candidates, from 0.
    pub(crate) fn waiting_hash(n: usize) -> [u8; 20] {
        let mut hash = [(n % 255) as u8 + 1; 20];
        hash[0] ^= (n / 255) as u8;
        hash
    }

    /// Waiting candidates of these names, in their order.
    pub(crate) fn waiting(store: &mut Store, names: &[&str]) -> Vec<i64> {
        use lodestar_store::import::{
            Decision, ImportBatch, ImportCandidate, ImportRecord, NewImportJob, Phase, Privacy,
        };
        let source = store.register_source("magnetico", "1", 1).unwrap();
        let job = store.create_import_job(&NewImportJob {
            adapter: "magnetico",
            adapter_ver: 1,
            dataset: b"ds",
            schema_sig: b"sig",
            options: b"",
            credential: None,
            at: 1,
        });
        let job = job.unwrap();
        let job = store.set_import_phase(job.id, job.revision, Phase::Reading, 1);
        let records: Vec<ImportRecord<'_>> = names
            .iter()
            .enumerate()
            .map(|(n, name)| {
                ImportRecord::Candidate(ImportCandidate {
                    hash: lodestar_metainfo::InfoHash(waiting_hash(n)),
                    hash_v2: None,
                    name: Some(name.as_bytes()),
                    size: None,
                    privacy: Privacy::Unknown,
                    source_at: None,
                    decision: Decision {
                        hits: &[],
                        marks: 0,
                        matched: None,
                        core_beneath: false,
                    },
                })
            })
            .collect();
        let put = store.commit_import_batch(&ImportBatch {
            job: job.unwrap().id,
            seq: 1,
            position: b"",
            source,
            source_bytes: 0,
            at: 1,
            class_gen: None,
            lists_epoch: None,
            records: &records,
        });
        put.unwrap();
        let page = store.waiting_candidates(0, 1024).unwrap();
        page.iter().map(|c| c.id).collect()
    }

    /// A candidate that can't be judged is held, and the sweep goes on to
    /// the rest; when most of a batch can't be, only the core's holds on the
    /// others are written, and the batch fails to be tried again.
    #[test]
    fn a_candidate_that_panics_is_held_unless_most_do() {
        let filter = core_filter();
        let mut rules = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let drop = lodestar_filter::Action::Drop.code();
        rules.add_rule("walk", drop, None, None).unwrap();
        let rules = crate::StoreFilter::read(&rules).unwrap();
        assert!(crate::load_filter(&filter, &rules).is_empty());
        let version = filter.current().version;
        let ctx = Backfill {
            quarantine_secs: 86_400,
            ..Backfill::default()
        };
        let sweep = |s: &mut Store| refile_candidates(s, &filter, version, 0, 512, &ctx);
        let left = |s: &Store| -> Vec<i64> {
            let page = s.waiting_candidates(0, 512).unwrap();
            page.iter().map(|c| c.id).collect()
        };

        let mut store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let ids = waiting(&mut store, &["Garden Tour", "Garden Tour"]);
        let done = panicking(&ids[..1], || sweep(&mut store)).unwrap().unwrap();
        assert_eq!((done.held, left(&store)), (1, ids[1..].to_vec()));
        let rule = store.quarantine_rule(&[1; 20]).unwrap();
        assert_eq!(rule.as_deref(), Some("CS-0a"));

        let mut store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let mut names = vec!["Garden Tour"; 20];
        names.extend([CORE, "Garden Walk"]);
        let ids = waiting(&mut store, &names);
        let failed = panicking(&ids[..20], || sweep(&mut store));
        assert!(failed.unwrap().unwrap().tripped);
        assert_eq!(left(&store), [&ids[..20], &ids[21..]].concat());
        let rule = store.quarantine_rule(&[21; 20]).unwrap();
        assert_eq!(rule.as_deref(), Some("CS-4a"));
        // Without the panic, your rule's too.
        assert_eq!(sweep(&mut store).unwrap().unwrap().held, 1);
        assert_eq!(left(&store), ids[..20]);
    }

    /// A drop rule of yours over a candidate leaves a torrent you corrected
    /// stored, unless the core holds the candidate too, or whether it does
    /// can't be told.
    #[test]
    fn a_candidate_the_core_may_hold_reaches_a_corrected_torrent() {
        for panics in [false, true] {
            let (mut store, ids) = library(["Garden Tour"]);
            let id = ids[0];
            waiting(&mut store, &["Garden Walk"]);
            // The torrent is stored under the hash paired with the record's.
            let row = store.torrent_any(id).unwrap().unwrap();
            let pair = "INSERT INTO swarm_pair_keys (k, sealed)
                 VALUES (pair_k(?1), pair_open(?1, ?2)), (pair_k(?2), pair_open(?2, ?1))";
            let hashes = [&[1; 20][..], &row.info_hash.0[..]];
            store.connection().execute(pair, hashes).unwrap();
            let own = lodestar_store::ClassCorrection {
                adult: None,
                not_junk: true,
            };
            assert!(store.set_correction(id, own).unwrap());
            let drop = lodestar_filter::Action::Drop.code();
            store.add_rule("walk", drop, None, None).unwrap();
            let filter = core_filter();
            let rules = crate::StoreFilter::read(&store).unwrap();
            assert!(crate::load_filter(&filter, &rules).is_empty());
            let version = filter.current().version;
            let ctx = Backfill {
                quarantine_secs: 86_400,
                ..Backfill::default()
            };
            PANICS_BENEATH.with(|p| p.set(panics));
            let done = refile_candidates(&mut store, &filter, version, 0, 10, &ctx);
            PANICS_BENEATH.with(|p| p.set(false));
            assert_eq!(done.unwrap().unwrap().held, 1);
            let stored = store.torrent_any(id).unwrap().is_some();
            assert_eq!(stored, !panics);
        }
    }

    /// A torrent or a candidate whose judging panics is held as one that
    /// can't be judged, and the pass goes on to the rest.
    #[test]
    fn what_cannot_be_judged_is_held() {
        use lodestar_store::{NewTorrent, StoreConfig};
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let (_, info, _) = crate::readings::legacy_torrent();
        let mut ids = Vec::new();
        for n in [1u8, 2] {
            let mut info = info.clone();
            info.v1 = Some(lodestar_metainfo::InfoHash([n; 20]));
            let put = store.insert(&[NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 0,
                metadata_at: 0,
                extra_flags: 0,
                source: dht,
            }]);
            ids.push(put.unwrap()[0].id());
        }
        let filter = crate::default_filter();
        let ctx = Backfill {
            filter: Some(&filter),
            quarantine_secs: 86_400,
            ..Backfill::default()
        };
        let b = panicking(&ids[..1], || enrich_stored_with(&mut store, 0, 10, &ctx));
        assert_eq!(b.unwrap().unwrap().held, vec![[1; 20]]);
        assert!(store.torrent_any(ids[0]).unwrap().is_none());
        let rule = store.quarantine_rule(&[1; 20]).unwrap();
        assert_eq!(rule.as_deref(), Some("CS-0a"));
        assert!(store.torrent_any(ids[1]).unwrap().is_some());
        let left = store.unenriched(0, ENRICHMENT_VERSION, 10).unwrap();
        assert_eq!(left, Vec::<i64>::new());

        let c = lodestar_store::import::WaitingCandidate {
            id: 1,
            hash: lodestar_metainfo::InfoHash([7; 20]),
            hash_v2: None,
            name: None,
            size: None,
            source_at: None,
        };
        let h = cannot_judge(&filter.current(), &c).unwrap();
        assert_eq!((h.rule.as_str(), h.hashes), ("CS-0a", vec![[7; 20]]));
    }

    /// The backfill judges a torrent it relabels adult in each of its
    /// readings: a rule that matches only a reading of the kept name in its
    /// legacy encoding holds it.
    #[test]
    fn the_backfill_judges_every_reading() {
        use lodestar_store::{ClassCorrection, NewTorrent, StoreConfig};
        let (_, info, word) = crate::readings::legacy_torrent();
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let id = store
            .insert(&[NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 0,
                metadata_at: 0,
                extra_flags: 0,
                source: dht,
            }])
            .unwrap()[0]
            .id();
        store
            .add_rule(
                &word,
                lodestar_filter::Action::Quarantine.code(),
                None,
                None,
            )
            .unwrap();
        let filter = crate::default_filter();
        let rules = crate::StoreFilter::read(&store).unwrap();
        assert!(crate::load_filter(&filter, &rules).is_empty());
        let fix = ClassCorrection {
            adult: Some(true),
            not_junk: false,
        };
        assert!(store.set_correction(id, fix).unwrap());
        store.mark_unenriched(&[id]).unwrap();
        let ctx = Backfill {
            filter: Some(&filter),
            quarantine_secs: 86_400,
            ..Backfill::default()
        };
        let b = enrich_stored_with(&mut store, 0, 10, &ctx)
            .unwrap()
            .unwrap();
        assert_eq!(b.held, vec![info.primary_hash().0]);
    }

    #[test]
    fn a_refused_file_list_is_skipped() {
        use lodestar_bencode::{OwnedValue, to_vec};
        use lodestar_store::{NewTorrent, StoreConfig};
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let mut ids = Vec::new();
        for name in ["first.mkv", "second.mkv"] {
            let raw = to_vec(&OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(1 << 20)),
                    (b"name".to_vec(), OwnedValue::from(name)),
                    (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
                ]
                .into_iter()
                .collect(),
            ));
            let info = lodestar_metainfo::Info::parse(&raw).unwrap();
            let new = NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 0,
                metadata_at: 0,
                extra_flags: 0,
                source: dht,
            };
            ids.push(store.insert(&[new]).unwrap()[0].id());
        }
        // A codec this build doesn't know: the store refuses the row.
        store
            .connection()
            .execute(
                "UPDATE torrent_files SET codec = 250 WHERE torrent_id = ?1",
                [ids[0]],
            )
            .unwrap();
        assert!(matches!(
            store.files(ids[0]),
            Err(lodestar_store::Error::FileListRefused)
        ));
        assert!(stored_files(&mut store, ids[0]).unwrap().is_none());
        let tree = stored_files(&mut store, ids[1]).unwrap().unwrap();
        assert_eq!(tree.files[0].path, vec![b"second.mkv".to_vec()]);
    }

    /// A rules change that lands between `apply_matches`'s two reads, in
    /// the API's order (the live rules, then the generation and the mark),
    /// isn't written over: the match is classified under the new rules, so
    /// the row stays marked. With the reads swapped it would be classified
    /// under the old rules and written under the new generation, clearing
    /// the mark.
    #[test]
    fn a_rules_change_between_the_reads_is_not_written_over() {
        use lodestar_bencode::{OwnedValue, to_vec};
        use lodestar_store::claims::{AdultEnrichment, AdultKind, Claims};
        use lodestar_store::{NewTorrent, StoreConfig};
        let name = "Studiox Garden Scene XXX 1080p";
        let raw = to_vec(&OwnedValue::Dict(
            [
                (b"length".to_vec(), OwnedValue::Int(900 << 20)),
                (b"name".to_vec(), OwnedValue::from(name)),
                (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20 * 900])),
            ]
            .into_iter()
            .collect(),
        ));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let enr = store.register_source("enr", "1", 0).unwrap();
        let id = store
            .insert(&[NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 0,
                metadata_at: 0,
                extra_flags: 0,
                source: dht,
            }])
            .unwrap()[0]
            .id();
        let files = file_infos(
            &info.files,
            info.path_encoding,
            lodestar_classify::payload::Layout::of(&info),
        );
        store
            .set_enrichments(&[(id, enrich_infos(name, &files).0)])
            .unwrap();
        assert_eq!(
            store.content_type(id).unwrap(),
            Some(ContentType::Adult.code())
        );
        let section = AdultEnrichment {
            kind: Some(AdultKind::Vr),
            ..AdultEnrichment::new("1")
        };
        let claims = Claims {
            adult: Some(section),
            ..Claims::default()
        };
        assert!(store.put_claims(id, enr, &claims, false).unwrap());
        let filter = std::sync::Arc::new(crate::default_filter());
        let live = filter.clone();
        BETWEEN_READS.with(|b| {
            *b.borrow_mut() = Some(Box::new(move |store: &mut Store| {
                let rule = store.add_class_rule("garden", false).unwrap();
                live.update_engine(|e| {
                    assert!(
                        e.load_class_rules(&[(rule, "garden".into(), false)])
                            .is_empty()
                    );
                });
                store.bump_class_gen().unwrap();
                store.mark_unenriched(&[id]).unwrap();
            }))
        });
        apply_matches(&mut store, &[id], &filter, AdultSources::default(), 0).unwrap();
        assert!(BETWEEN_READS.with(|b| b.borrow().is_none()), "the hook ran");
        let e = store.enrichment(id).unwrap().unwrap();
        assert_ne!(e.version, ENRICHMENT_VERSION, "still marked");
        let r = Record::decode(&e.data).unwrap();
        assert_ne!(r.adult_kind, Some(lodestar_classify::AdultKind::Vr));
    }

    fn file(path: &[&[u8]], size: u64) -> File {
        File {
            path: path.iter().map(|s| s.to_vec()).collect(),
            size,
            attrs: FileAttrs::empty(),
            symlink_target: None,
            pieces_root: None,
            hashes: Default::default(),
        }
    }

    #[test]
    fn enriches_from_decoded_paths() {
        let files = [
            file(&[b"Show.S01E01.1080p.mkv"], 900),
            file(&[b"Show.S01E02.1080p.mkv"], 800),
        ];
        let e = enrich(
            "a8f3x",
            &files,
            TextEncoding::UTF8,
            lodestar_classify::payload::Layout::new(1 << 20, false),
        );
        assert_eq!(e.version, ENRICHMENT_VERSION);
        assert_eq!(
            ContentType::from_code(e.content_type),
            Some(ContentType::Tv)
        );
        let r = Record::decode(&e.data).unwrap();
        assert_eq!(r.release("title"), Some("Show"));
        assert!(r.ambiguous);
        assert_eq!(r.release("pack"), Some("yes"));
    }
}
