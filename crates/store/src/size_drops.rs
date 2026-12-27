//! What a payload signature on the floor (CS-8a) dropped, and taking a
//! confirmation back (§20.5.2).
//!
//! - **A drop by sizes records its cause** ([`note`]): `cs_sig_drops` links
//!   each hash CS-8a drops to every signature that matched, from the
//!   decision's own evidence, in the transaction that writes the drop.
//! - **Taking an entry back** ([`Store::take_back_cs`]) removes the entry,
//!   the signatures no remaining entry gives, and the tombstones the entry
//!   itself caused; an entry an import gives too stays as the import's.
//!   Then [`Store::release_unfounded`] releases each drop none of whose
//!   signatures is on the floor any more. An entry whose own sizes, or a
//!   drop's, another entry still blocks becomes a drop by sizes.
//! - **Nothing else is lifted:** not a hold by another rule or a list, nor
//!   a drop another signature on the floor also matched, nor one whose
//!   hash, or a hash paired with it, the floor itself holds.
//! - **What a row covered comes back when it ends** ([`uncover`], which
//!   every release calls): a drop by sizes under an adult hold's row, and a
//!   worker's floor report that a drop or an entry's row replaced
//!   (`cs_drop_reports`), for the rest of its time.
//! - Released means that the hash may be fetched again. No torrent is put
//!   back, and every rule judges it afresh.
//!
//! The start runs [`Store::release_unfounded`] too: a batch judged before
//! an entry was taken back may commit its drop after it.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::hold_sig::Payload;
use crate::pairs::Hold;
use crate::{MARK_CHUNK, Result, Store};

/// The tag of a matched payload signature in a decision's evidence codes
/// (the filter's `Evidence::Payload`), followed by the signature's eight
/// bytes, lowest first. `crates/pipeline/tests/floor_sig_pin.rs` holds the
/// two equal.
pub const PAYLOAD_EVIDENCE: u8 = 10;

/// The rule a payload signature drops by.
pub(crate) const RULE: &str = crate::FLOOR_RULES[2];

/// The rule of a tombstone your own CS-1 entry causes.
const ENTRY_RULE: &str = crate::FLOOR_RULES[0];

/// `cs_hashes.origin` of an imported entry.
const IMPORTED: u8 = 2;

/// The signatures CS-8a's evidence names. Its evidence is nothing else.
pub fn matched(evidence: &[u8]) -> Vec<u64> {
    evidence
        .chunks_exact(9)
        .take_while(|c| c[0] == PAYLOAD_EVIDENCE)
        .map(|c| u64::from_le_bytes(c[1..].try_into().expect("eight bytes")))
        .collect()
}

/// Links each of `hashes`, dropped by CS-8a, to the signatures that
/// matched it.
pub(crate) fn note(tx: &Transaction<'_>, hashes: &[[u8; 20]], evidence: &[u8]) -> Result<()> {
    let mut link =
        tx.prepare_cached("INSERT OR IGNORE INTO cs_sig_drops (hash, sig) VALUES (?1, ?2)")?;
    for sig in matched(evidence) {
        for h in hashes {
            link.execute(params![&h[..], sig as i64])?;
        }
    }
    Ok(())
}

/// Before a drop by sizes or an entry's row takes `h`'s tombstone: a
/// worker's floor report there is kept beside it, with its time.
fn note_report(c: &Connection, h: &[u8; 20]) -> Result<()> {
    c.prepare_cached(&format!(
        "INSERT OR REPLACE INTO cs_drop_reports (hash, rule, at)
         SELECT hash, rule, at FROM tombstones WHERE hash = ?1 AND {}",
        crate::filter::worker_floor_sql("rule")
    ))?
    .execute([&h[..]])?;
    Ok(())
}

/// [`note_report`] for each of `hashes` that a tombstone by `rule` is about
/// to hold, if taking an entry back can lift that rule's row.
pub(crate) fn note_reports(c: &Connection, hashes: &[[u8; 20]], rule: &str) -> Result<()> {
    if rule == RULE || rule == ENTRY_RULE {
        for h in hashes {
            note_report(c, h)?;
        }
    }
    Ok(())
}

/// A worker's report on a hash that has a row already, which stays: kept
/// beside a row that taking an entry back can lift.
pub(crate) fn note_late_report(c: &Connection, h: &[u8; 20], rule: &str, at: i64) -> Result<()> {
    c.prepare_cached(&format!(
        "INSERT INTO cs_drop_reports (hash, rule, at)
         SELECT hash, ?2, ?3 FROM tombstones WHERE hash = ?1 AND rule IN ('{RULE}', '{ENTRY_RULE}')
         ON CONFLICT (hash) DO UPDATE SET rule = excluded.rule, at = excluded.at
         WHERE excluded.at > cs_drop_reports.at"
    ))?
    .execute(params![&h[..], rule, at])?;
    Ok(())
}

/// Tombstones `h` as a drop by sizes: in place of its own entry's row or a
/// worker's report, whose time it takes, and beside no other row. What the
/// row before it read says nothing about this one, so it has no mark
/// ([`crate::filter::LISTED`]).
fn hold_by_sizes(c: &Connection, h: &[u8; 20], at: i64) -> Result<()> {
    note_report(c, h)?;
    c.prepare_cached(&format!(
        "INSERT INTO tombstones (hash, rule, at) VALUES (?1, '{RULE}', ?2)
         ON CONFLICT (hash) DO UPDATE SET rule = excluded.rule, listed = NULL
         WHERE tombstones.rule = '{ENTRY_RULE}' OR {}",
        crate::filter::worker_floor_sql("tombstones.rule")
    ))?
    .execute(params![&h[..], at])?;
    Ok(())
}

/// What still holds `h` once a row of its own ended, which was last held at
/// `at`: a drop by sizes while a signature that matched it is on the floor,
/// else a worker's report a row replaced. Nothing if it has a row. Without
/// `sizes` (what was released is a drop by sizes itself), only the report.
pub(crate) fn uncover(c: &Connection, h: &[u8; 20], at: i64, sizes: bool) -> Result<()> {
    if c.prepare_cached("SELECT 1 FROM tombstones WHERE hash = ?1")?
        .exists([&h[..]])?
    {
        return Ok(());
    }
    if sizes && founded(c, h)? {
        return hold_by_sizes(c, h, at);
    }
    let n = c
        .prepare_cached(
            "INSERT INTO tombstones (hash, rule, at)
             SELECT hash, rule, at FROM cs_drop_reports WHERE hash = ?1",
        )?
        .execute([&h[..]])?;
    if n > 0 {
        c.prepare_cached("DELETE FROM cs_drop_reports WHERE hash = ?1")?
            .execute([&h[..]])?;
    }
    Ok(())
}

/// What taking entries back did ([`Store::take_back_cs`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TakenBack {
    /// Entries removed.
    pub entries: usize,
    /// The signatures no remaining entry gives, removed with them.
    pub sigs: Vec<u64>,
    /// The hashes no longer held by anything, of the entries' own.
    pub freed: Vec<[u8; 20]>,
    /// Your entries among the hashes given: no longer yours.
    pub own: Vec<[u8; 20]>,
    /// Of those, the ones an import gives too: still in the floor, as the
    /// import's.
    pub kept: Vec<[u8; 20]>,
}

/// A CS-1 entry you made yourself ([`Store::own_cs_entries`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnEntry {
    /// Its hash, then those paired with it that are your entries too.
    pub hashes: Vec<[u8; 20]>,
    /// Reported, rather than confirmed in the review queue.
    pub reported: bool,
    pub added_at: i64,
    /// What it blocks by file sizes, if anything.
    pub payloads: Vec<OwnPayload>,
}

/// A payload signature one of your entries gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnPayload {
    pub payload: Payload,
    /// Hashes it has dropped, that are still dropped for it.
    pub dropped: u64,
    /// An entry besides this one gives it too, or it was kept without an
    /// entry: taking this one back leaves it.
    pub shared: bool,
}

/// Whether the floor itself (its hash entries, or a floor-marked list)
/// holds `h` or a hash paired with it.
fn floored(c: &Connection, h: &[u8; 20]) -> Result<bool> {
    for p in crate::pairs::with_partners(c, std::slice::from_ref(h))? {
        if crate::pairs::hold_of(c, &p)? == Some(Hold::Floor) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a signature on the floor dropped `h`.
fn founded(c: &Connection, h: &[u8; 20]) -> Result<bool> {
    Ok(c.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM cs_sig_drops d JOIN cs_sigs s ON s.sig = d.sig
                        WHERE d.hash = ?1)",
    )?
    .query_row([&h[..]], |r| r.get(0))?)
}

/// Gives each of `all`, the hashes of one torrent, every signature on the
/// floor that one of them is linked to, so that they stand and go together.
/// Whether there's any.
fn share_causes(tx: &Transaction<'_>, all: &[[u8; 20]]) -> Result<bool> {
    let mut sigs: Vec<i64> = Vec::new();
    let mut on_floor = tx.prepare_cached(
        "SELECT d.sig FROM cs_sig_drops d JOIN cs_sigs s ON s.sig = d.sig WHERE d.hash = ?1",
    )?;
    for h in all {
        for sig in on_floor.query_map([&h[..]], |r| r.get(0))? {
            sigs.push(sig?);
        }
    }
    let mut link =
        tx.prepare_cached("INSERT OR IGNORE INTO cs_sig_drops (hash, sig) VALUES (?1, ?2)")?;
    for sig in &sigs {
        for h in all {
            link.execute(params![&h[..], sig])?;
        }
    }
    Ok(!sigs.is_empty())
}

/// Deletes the tombstones of `hashes` that `rule` wrote, with the copies
/// their partners were given, and puts back what each covered
/// ([`uncover`]). Adds the hashes nothing holds any more to `free`: asked
/// once all are gone, since paired hashes hold each other. Whether there
/// was any.
fn release_by(
    tx: &Transaction<'_>,
    hashes: &[[u8; 20]],
    rule: &str,
    free: &mut Vec<[u8; 20]>,
) -> Result<bool> {
    let mut gone: Vec<([u8; 20], i64)> = Vec::new();
    let mut del = tx.prepare_cached("DELETE FROM tombstones WHERE hash = ?1 AND rule = ?2")?;
    for h in hashes {
        let rows: Vec<_> = crate::pairs::rows_of(tx, "tombstones", h, "true")?
            .into_iter()
            .filter(|(r, _)| r == rule)
            .collect();
        let Some(&(_, at)) = rows.first() else {
            continue;
        };
        del.execute(params![&h[..], rule])?;
        gone.push((*h, at));
        let copies = crate::pairs::release_copies(tx, "tombstones", h, &rows)?;
        gone.extend(copies.into_iter().map(|p| (p, at)));
    }
    for (g, at) in &gone {
        uncover(tx, g, *at, true)?;
    }
    for (g, _) in &gone {
        if !crate::pairs::row_held(tx, g)? {
            free.push(*g);
        }
    }
    Ok(!gone.is_empty())
}

impl Store {
    /// Takes your own CS-1 entries back (§20.5.2), in one transaction: the
    /// entries go, and the signatures no remaining entry gives
    /// ([`Store::remove_cs`]), and of the holds on their hashes only the
    /// tombstones the entries themselves caused. A hash whose sizes, or a
    /// drop's, a signature left on the floor still refuses stays held for
    /// them, and so does one a worker reported. An entry an import gives
    /// too stays as the import's, and an imported one that isn't yours is
    /// left alone. Call [`Store::release_unfounded`] once the engine has
    /// dropped the signatures.
    pub fn take_back_cs(&mut self, hashes: &[[u8; 20]]) -> Result<TakenBack> {
        let tx = crate::begin_write(&mut self.conn)?;
        let mut own: Vec<[u8; 20]> = Vec::new();
        let mut kept: Vec<([u8; 20], i64)> = Vec::new();
        // Each one's time, and the signatures it gave.
        let mut had: Vec<(i64, Vec<i64>)> = Vec::new();
        let mut seen: HashSet<[u8; 20]> = HashSet::new();
        {
            let files = crate::floor::listed_by_files(&tx)?;
            let mut entry = tx.prepare_cached(
                "SELECT imported, added_at FROM cs_hashes WHERE hash = ?1 AND origin < ?2",
            )?;
            let mut gave = tx.prepare_cached("SELECT sig FROM cs_sig_hashes WHERE hash = ?1")?;
            for h in hashes.iter().filter(|h| seen.insert(**h)) {
                let found: Option<(bool, i64)> = entry
                    .query_row(params![&h[..], IMPORTED], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                if let Some((imported, at)) = found {
                    own.push(*h);
                    let sigs = gave.query_map([&h[..]], |r| r.get(0))?;
                    had.push((at, sigs.collect::<rusqlite::Result<_>>()?));
                    if imported || files.contains(h) {
                        kept.push((*h, at));
                    }
                }
            }
        }
        let (entries, sigs) = crate::filter::remove_entries(&tx, &own)?;
        {
            let mut keep = tx.prepare_cached(
                "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, ?2, ?3)",
            )?;
            for (h, at) in &kept {
                keep.execute(params![&h[..], IMPORTED, at])?;
            }
        }
        crate::floor::sync_lists(&tx)?;
        let mut freed: HashSet<[u8; 20]> = HashSet::new();
        {
            let mut link = tx.prepare_cached(
                "INSERT OR IGNORE INTO cs_sig_drops (hash, sig)
                 SELECT ?1, sig FROM cs_sigs WHERE sig = ?2",
            )?;
            for (h, (at, gave)) in own.iter().zip(&had) {
                for sig in gave {
                    link.execute(params![&h[..], sig])?;
                }
                if floored(&tx, h)? {
                    continue;
                }
                let all = crate::pairs::with_partners(&tx, &[*h])?;
                let by_sizes = share_causes(&tx, &all)?;
                if by_sizes {
                    // Its sizes still refuse it, for another entry.
                    for p in &all {
                        hold_by_sizes(&tx, p, *at)?;
                    }
                    continue;
                }
                // Confirming one took a row that covered a report.
                for p in &all {
                    uncover(&tx, p, *at, true)?;
                }
                let mut free = Vec::new();
                release_by(&tx, &all, ENTRY_RULE, &mut free)?;
                freed.extend(free);
            }
        }
        tx.commit()?;
        if !freed.is_empty() {
            self.scrub_wal();
        }
        Ok(TakenBack {
            entries,
            sigs,
            freed: freed.into_iter().collect(),
            kept: kept.into_iter().map(|(h, _)| h).collect(),
            own,
        })
    }

    /// Releases every drop by CS-8a none of whose signatures is on the
    /// floor any more, in transactions of up to [`MARK_CHUNK`] hashes, and
    /// calls `released` after each with the hashes nothing holds any more.
    /// Once no signature is left at all, also the drops that don't record
    /// their cause (written before V29): none has a reason then. Returns how
    /// many hashes were released.
    pub fn release_unfounded(&mut self, mut released: impl FnMut(&[[u8; 20]])) -> Result<usize> {
        // Nothing dropped by sizes records a cause that's gone: the usual
        // case, one read.
        let gone: Vec<i64> = self
            .conn
            .prepare_cached("SELECT DISTINCT sig FROM cs_sig_drops EXCEPT SELECT sig FROM cs_sigs")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut total = 0;
        let mut deleted = false;
        for sig in gone {
            let mut after: Vec<u8> = Vec::new();
            loop {
                let tx = crate::begin_write(&mut self.conn)?;
                let (page, free, any) = unfounded_page(&tx, sig, &after)?;
                tx.commit()?;
                deleted |= any;
                total += free.len();
                released(&free);
                match page {
                    Some(last) => after = last,
                    None => break,
                }
            }
        }
        let none_left: bool =
            self.conn
                .query_row("SELECT NOT EXISTS (SELECT 1 FROM cs_sigs)", [], |r| {
                    r.get(0)
                })?;
        if none_left {
            let mut after: Vec<u8> = Vec::new();
            loop {
                let tx = crate::begin_write(&mut self.conn)?;
                let (page, free, any) = unlinked_page(&tx, &after)?;
                tx.commit()?;
                deleted |= any;
                total += free.len();
                released(&free);
                match page {
                    Some(last) => after = last,
                    None => break,
                }
            }
        }
        if deleted {
            self.scrub_wal();
        }
        Ok(total)
    }

    /// Your own CS-1 entries (confirmed or reported, never imported),
    /// newest first, after `before` (`(added_at, hash)`, exclusive), at
    /// most `limit`. A torrent whose two hashes are both entries is one, at
    /// the place of the one listed first.
    pub fn own_cs_entries(
        &self,
        before: Option<(i64, [u8; 20])>,
        limit: usize,
    ) -> Result<Vec<OwnEntry>> {
        let (at, hash) = before.map_or((i64::MAX, None), |(at, h)| (at, Some(h.to_vec())));
        let mut stmt = self.conn.prepare_cached(
            "SELECT hash, origin, added_at FROM cs_hashes
             WHERE origin < 2 AND (?1 IS NULL OR added_at < ?2 OR (added_at = ?2 AND hash > ?1))
             ORDER BY added_at DESC, hash",
        )?;
        let mut mine = self
            .conn
            .prepare_cached("SELECT added_at FROM cs_hashes WHERE hash = ?1 AND origin < 2")?;
        let mut rows = stmt.query(params![hash, at])?;
        let mut out = Vec::new();
        let mut read = Given::new();
        while out.len() < limit {
            let Some(r) = rows.next()? else { break };
            let h = <[u8; 20]>::try_from(r.get::<_, Vec<u8>>(0)?)
                .map_err(|_| crate::Error::Corrupt("hash is not 20 bytes"))?;
            let (origin, added_at): (u8, i64) = (r.get(1)?, r.get(2)?);
            let mut hashes = vec![h];
            let mut listed = false;
            for p in crate::pairs::with_partners(&self.conn, &[h])? {
                if p == h {
                    continue;
                }
                let theirs: Option<i64> = mine.query_row([&p[..]], |r| r.get(0)).optional()?;
                if let Some(t) = theirs {
                    listed |= t > added_at || (t == added_at && p < h);
                    hashes.push(p);
                }
            }
            if listed {
                continue;
            }
            let payloads = self.own_payloads(&hashes, &mut read)?;
            out.push(OwnEntry {
                hashes,
                reported: origin == 1,
                added_at,
                payloads,
            });
        }
        Ok(out)
    }

    /// How many dropped hashes taking `hashes` back would release, at most:
    /// those its entries caused, those only its signatures did, and, when
    /// it leaves no signature on the floor, those that record no cause.
    pub fn take_back_releases(&self, hashes: &[[u8; 20]]) -> Result<u64> {
        let n = |sql: &str| -> Result<u64> {
            let n: i64 = self.conn.prepare_cached(sql)?.query_row([], |r| r.get(0))?;
            Ok(n as u64)
        };
        let mut total = self.tombstones_among(hashes)? as u64;
        let mut going = 0;
        for p in self
            .own_payloads(hashes, &mut Given::new())?
            .iter()
            .filter(|p| !p.shared)
        {
            going += 1;
            total += p.dropped;
        }
        if going > 0 && going == n("SELECT count(*) FROM cs_sigs")? {
            total += n(&format!(
                "SELECT count(*) FROM tombstones t WHERE rule = '{RULE}'
                     AND NOT EXISTS (SELECT 1 FROM cs_sig_drops d WHERE d.hash = t.hash)"
            ))?;
        }
        Ok(total)
    }

    /// The payloads `hashes`, taken together, give the floor. Each
    /// signature is read, and its drops counted, once into `read`: many
    /// entries can share one.
    fn own_payloads(&self, hashes: &[[u8; 20]], read: &mut Given) -> Result<Vec<OwnPayload>> {
        let mut sigs: Vec<i64> = Vec::new();
        let mut given = self
            .conn
            .prepare_cached("SELECT sig FROM cs_sig_hashes WHERE hash = ?1")?;
        for h in hashes {
            for sig in given.query_map([&h[..]], |r| r.get(0))? {
                let sig = sig?;
                if !sigs.contains(&sig) {
                    sigs.push(sig);
                }
            }
        }
        let mut by = self.conn.prepare_cached(
            "SELECT l.hash FROM cs_sig_hashes l JOIN cs_hashes c ON c.hash = l.hash
             WHERE l.sig = ?1",
        )?;
        let mut row = self.conn.prepare_cached(
            "SELECT files, bytes,
                    (SELECT count(*) FROM cs_sig_drops d JOIN tombstones t ON t.hash = d.hash
                     WHERE d.sig = ?1 AND t.rule = ?2)
             FROM cs_sigs WHERE sig = ?1",
        )?;
        let mut out = Vec::new();
        for sig in sigs {
            if let Some(found) = read.get(&sig) {
                out.extend(found.as_ref().map(|g| g.of(hashes)));
                continue;
            }
            let entries = by
                .query_map([sig], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let found = row
                .query_row(params![sig, RULE], |r| {
                    Ok((
                        Payload {
                            sig: sig as u64,
                            files: r.get::<_, Option<i64>>(0)?.map(|n| n as u64),
                            bytes: r.get::<_, Option<i64>>(1)?.map(|n| n as u64),
                        },
                        r.get::<_, i64>(2)? as u64,
                    ))
                })
                .optional()?;
            let found = found.map(|(payload, dropped)| GivenPayload {
                payload,
                dropped,
                entries,
            });
            out.extend(found.as_ref().map(|g| g.of(hashes)));
            read.insert(sig, found);
        }
        Ok(out)
    }

    /// The payload a report or confirmation of `hash` would block by its
    /// sizes: a hold's, or what's stored under it. `None` when it would
    /// block only the torrent itself.
    pub fn payload_for(&mut self, hash: &[u8; 20]) -> Result<Option<Payload>> {
        let tx = self.conn.transaction()?;
        let given = crate::filter::floor_sigs(&tx, &self.codec, std::slice::from_ref(hash))?;
        Ok(given.into_iter().next().map(|(_, p)| p))
    }
}

/// What [`Store::own_payloads`] has read, by signature.
type Given = HashMap<i64, Option<GivenPayload>>;

/// A signature's payload, the drops that stand for it, and every entry that
/// gives it.
struct GivenPayload {
    payload: Payload,
    dropped: u64,
    entries: HashSet<[u8; 20]>,
}

impl GivenPayload {
    /// As the entry with `hashes` gives it.
    fn of(&self, hashes: &[[u8; 20]]) -> OwnPayload {
        let mine: HashSet<_> = hashes.iter().collect();
        let mine = mine.iter().filter(|h| self.entries.contains(**h)).count();
        OwnPayload {
            payload: self.payload,
            dropped: self.dropped,
            shared: self.entries.len() > mine,
        }
    }
}

/// Where a page ended, if there may be more, the hashes it freed, and
/// whether it deleted a tombstone.
type Page = (Option<Vec<u8>>, Vec<[u8; 20]>, bool);

/// One page of the hashes linked to `sig`, which left the floor.
fn unfounded_page(tx: &Transaction<'_>, sig: i64, after: &[u8]) -> Result<Page> {
    // Read again here: a confirmation since may have put it back.
    let hashes = page_of(
        tx,
        "SELECT hash FROM cs_sig_drops
         WHERE sig = ?1 AND hash > ?2 AND NOT EXISTS (SELECT 1 FROM cs_sigs WHERE sig = ?1)
         ORDER BY hash LIMIT ?3",
        params![sig, after, MARK_CHUNK as i64],
    )?;
    crate::floor::sync_lists(tx)?;
    let mut unlink = tx.prepare_cached("DELETE FROM cs_sig_drops WHERE hash = ?1 AND sig = ?2")?;
    let mut linked =
        tx.prepare_cached("SELECT EXISTS (SELECT 1 FROM cs_sig_drops WHERE hash = ?1)")?;
    let (mut free, mut any) = (Vec::new(), false);
    for h in &hashes {
        // A partner a signature left on the floor dropped keeps it too.
        let all = crate::pairs::with_partners(tx, &[*h])?;
        if !share_causes(tx, &all)? {
            // Its link stays with it: the entry that holds it may be taken
            // back in its turn.
            if floored(tx, h)? {
                continue;
            }
            // With its partners' drops whose causes are gone too.
            let mut group = vec![*h];
            for p in all.iter().filter(|p| *p != h) {
                if linked.query_row([&p[..]], |r| r.get(0))? {
                    group.push(*p);
                }
            }
            any |= release_by(tx, &group, RULE, &mut free)?;
        }
        unlink.execute(params![&h[..], sig])?;
    }
    Ok((next(&hashes), free, any))
}

/// One page of CS-8a's tombstones that record no cause, once no signature
/// is on the floor.
fn unlinked_page(tx: &Transaction<'_>, after: &[u8]) -> Result<Page> {
    let hashes = page_of(
        tx,
        "SELECT hash FROM tombstones t
         WHERE rule = ?1 AND hash > ?2 AND NOT EXISTS (SELECT 1 FROM cs_sigs)
             AND NOT EXISTS (SELECT 1 FROM cs_sig_drops d WHERE d.hash = t.hash)
         ORDER BY hash LIMIT ?3",
        params![RULE, after, MARK_CHUNK as i64],
    )?;
    crate::floor::sync_lists(tx)?;
    let (mut free, mut any) = (Vec::new(), false);
    for h in &hashes {
        if !floored(tx, h)? {
            let all = crate::pairs::with_partners(tx, &[*h])?;
            any |= release_by(tx, &all, RULE, &mut free)?;
        }
    }
    Ok((next(&hashes), free, any))
}

fn page_of(tx: &Transaction<'_>, sql: &str, args: impl rusqlite::Params) -> Result<Vec<[u8; 20]>> {
    let mut stmt = tx.prepare_cached(sql)?;
    let rows = stmt.query_map(args, |r| r.get::<_, [u8; 20]>(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn next(page: &[[u8; 20]]) -> Option<Vec<u8>> {
    (page.len() == MARK_CHUNK)
        .then(|| page.last().map(|h| h.to_vec()))
        .flatten()
}

/// Whether `conn` has V29's table and columns: a rollback's copy may be
/// older.
pub(crate) fn has_schema(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'cs_sig_drops')
            AND EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'cs_drop_reports')
            AND EXISTS (SELECT 1 FROM pragma_table_info('quarantine') WHERE name = 'bytes')
            AND EXISTS (SELECT 1 FROM pragma_table_info('cs_sigs') WHERE name = 'bytes')
            AND EXISTS (SELECT 1 FROM pragma_table_info('cs_hashes') WHERE name = 'imported')",
        [],
        |r| r.get(0),
    )
}

/// Before a rollback's copy takes the live store's holds: an entry that is
/// yours in one of them and an import's in the other is both. And why each
/// drop stands, which settles whether an adult hold's row may replace one.
/// Links only ever say why a drop stands, and the copy keeps its own floor
/// beside the live store's, so no drop is released sooner for them.
pub(crate) fn carry_first(tx: &Connection, live: &Connection) -> rusqlite::Result<()> {
    if !has_schema(tx)? {
        return Ok(());
    }
    let mut both = tx.prepare(
        "UPDATE cs_hashes SET imported = 1 WHERE hash = ?1 AND (origin = ?2) != (?3 = ?2)",
    )?;
    let mut stmt = live.prepare("SELECT hash, origin FROM cs_hashes")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        both.execute(params![
            r.get::<_, Vec<u8>>(0)?,
            IMPORTED,
            r.get::<_, i64>(1)?
        ])?;
    }
    if !has_schema(live)? {
        return Ok(());
    }
    let mut add = tx.prepare("INSERT OR IGNORE INTO cs_sig_drops (hash, sig) VALUES (?1, ?2)")?;
    let mut stmt = live.prepare("SELECT hash, sig FROM cs_sig_drops")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        add.execute(params![r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?])?;
    }
    Ok(())
}

/// Before a rollback's copy releases anything: the reports it kept beside a
/// row go, since only the live store's count ([`carry`]). One that isn't
/// there has lapsed, or its worker was revoked.
pub(crate) fn clear_reports(tx: &Connection, live: &Connection) -> rusqlite::Result<()> {
    if has_schema(tx)? && has_schema(live)? {
        tx.execute("DELETE FROM cs_drop_reports", [])?;
    }
    Ok(())
}

/// After the holds: a rollback's copy takes the sizes of what the live
/// store's signatures block, and the workers' reports that a drop, an entry
/// or its row replaced, where both stores have them. A report that's a row
/// in the live store is kept beside the copy's own row, if that stayed.
pub(crate) fn carry(tx: &Connection, live: &Connection) -> rusqlite::Result<()> {
    if !has_schema(tx)? || !has_schema(live)? {
        return Ok(());
    }
    let worker = crate::filter::worker_floor_sql("rule");
    for (from, add) in [
        (
            "SELECT hash, rule, at FROM cs_drop_reports".to_owned(),
            "INSERT OR REPLACE INTO cs_drop_reports (hash, rule, at) VALUES (?1, ?2, ?3)"
                .to_owned(),
        ),
        (
            format!("SELECT hash, rule, at FROM tombstones WHERE {worker}"),
            format!(
                "INSERT OR REPLACE INTO cs_drop_reports (hash, rule, at)
                 SELECT hash, ?2, ?3 FROM tombstones WHERE hash = ?1 AND NOT {worker}"
            ),
        ),
    ] {
        let mut add = tx.prepare(&add)?;
        let mut stmt = live.prepare(&from)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            add.execute(params![
                r.get::<_, Vec<u8>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?
            ])?;
        }
    }
    let mut both = tx.prepare("UPDATE cs_hashes SET imported = 1 WHERE hash = ?1")?;
    let mut stmt = live.prepare("SELECT hash FROM cs_hashes WHERE imported")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        both.execute([r.get::<_, Vec<u8>>(0)?])?;
    }
    for (table, key) in [("cs_sigs", "sig"), ("quarantine", "hash")] {
        let mut put = tx.prepare(&format!(
            "UPDATE {table} SET files = ?2, bytes = ?3
             WHERE {key} = ?1 AND sig = ?4 AND files IS NULL"
        ))?;
        let mut stmt = live.prepare(&format!(
            "SELECT {key}, files, bytes, sig FROM {table} WHERE files IS NOT NULL"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            put.execute(params![
                r.get::<_, rusqlite::types::Value>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, i64>(3)?,
            ])?;
        }
    }
    Ok(())
}
