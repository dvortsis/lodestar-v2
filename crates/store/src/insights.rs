//! Insights rollups (architecture §7): small additive counter tables the
//! pipeline flushes inside the writer's transaction. The store treats
//! metric, dimension, stage and reason codes as opaque; their meanings are
//! defined by the pipeline and are persisted, so append only.

use std::collections::{BTreeMap, HashMap};

use rusqlite::{Connection, params};

use crate::sources::SourceId;
use crate::{Error, Result, Store};

/// An increment to `rollup_hour`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counter {
    /// Unix time / 3600.
    pub hour: i64,
    pub metric: u32,
    pub dim: u32,
    pub key: i64,
    pub value: i64,
}

/// An increment to the discovery-cohort funnel (`cohort_hour`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CohortCount {
    /// Discovery hour.
    pub cohort: i64,
    pub source: SourceId,
    pub stage: u8,
    /// 0 for a stage reached; otherwise the terminal loss reason.
    pub reason: u8,
    pub count: i64,
}

/// A trend annotation (restart, upgrade, config change, …).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub at: i64,
    pub kind: u32,
    pub detail: String,
}

pub(crate) fn write(
    conn: &Connection,
    counters: &[Counter],
    cohorts: &[CohortCount],
    events: &[Event],
) -> Result<()> {
    if !counters.is_empty() {
        let mut stmt = conn.prepare_cached(
            "INSERT INTO rollup_hour (hour, metric, dim, key, value) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT DO UPDATE SET value = value + excluded.value",
        )?;
        for c in counters {
            stmt.execute(params![c.hour, c.metric, c.dim, c.key, c.value])?;
        }
    }
    if !cohorts.is_empty() {
        let mut stmt = conn.prepare_cached(
            "INSERT INTO cohort_hour (cohort, source, stage, reason, count)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT DO UPDATE SET count = count + excluded.count",
        )?;
        for c in cohorts {
            stmt.execute(params![
                c.cohort,
                c.source.get(),
                c.stage,
                c.reason,
                c.count
            ])?;
        }
    }
    if !events.is_empty() {
        let mut stmt =
            conn.prepare_cached("INSERT INTO events (at, kind, detail) VALUES (?1, ?2, ?3)")?;
        for e in events {
            stmt.execute(params![e.at, e.kind, e.detail])?;
        }
    }
    Ok(())
}

/// [`write`] for a running pipeline, whose counts wait in memory for a few
/// seconds: a source purged meanwhile has none any more, so its are left out.
pub(crate) fn write_live(
    conn: &Connection,
    counters: &[Counter],
    cohorts: &[CohortCount],
    events: &[Event],
) -> Result<()> {
    if counters.is_empty() && cohorts.is_empty() {
        return write(conn, &[], &[], events);
    }
    let purged = crate::sources::purged_mask(conn)?;
    if purged == 0 {
        return write(conn, counters, cohorts, events);
    }
    let gone = |source: u32| source < 64 && purged & (1u64 << source) != 0;
    let counters: Vec<Counter> = (counters.iter().copied())
        .filter(|c| !(crate::unverified::BY_SOURCE.contains(&c.metric) && gone(c.dim)))
        .collect();
    let cohorts: Vec<CohortCount> = (cohorts.iter().copied())
        .filter(|c| !gone(u32::from(c.source.get())))
        .collect();
    write(conn, &counters, &cohorts, events)
}

impl Store {
    /// One metric's counters for hours in `from..to`.
    pub fn rollup(&self, metric: u32, from: i64, to: i64) -> Result<Vec<Counter>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT hour, dim, key, value FROM rollup_hour
             WHERE hour >= ?1 AND hour < ?2 AND metric = ?3
             ORDER BY hour, dim, key",
        )?;
        let rows = stmt.query_map(params![from, to, metric], |r| {
            Ok(Counter {
                hour: r.get(0)?,
                metric,
                dim: r.get(1)?,
                key: r.get(2)?,
                value: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The funnel for cohorts in `from..to`.
    pub fn cohorts(&self, from: i64, to: i64) -> Result<Vec<CohortCount>> {
        let mut stmt = self.conn.prepare_cached(COHORT_ROWS)?;
        let rows = stmt.query_map(params![from, to], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, u8>(2)?,
                r.get::<_, u8>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        rows.map(|row| {
            let (cohort, source, stage, reason, count) = row?;
            Ok(CohortCount {
                cohort,
                source: SourceId::from_sql(source)?,
                stage,
                reason,
                count,
            })
        })
        .collect()
    }

    /// Events with `from <= at < to`, oldest first.
    pub fn events(&self, from: i64, to: i64) -> Result<Vec<Event>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT at, kind, detail FROM events WHERE at >= ?1 AND at < ?2 ORDER BY at, id",
        )?;
        let rows = stmt.query_map(params![from, to], |r| {
            Ok(Event {
                at: r.get(0)?,
                kind: r.get(1)?,
                detail: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The newest event of one of `kinds`, if any. It walks the table
    /// back from the newest row and stops at the first match.
    pub fn last_event(&self, kinds: &[u32]) -> Result<Option<Event>> {
        if kinds.is_empty() {
            return Ok(None);
        }
        let marks = vec!["?"; kinds.len()].join(", ");
        let mut stmt = self.conn.prepare(&format!(
            "SELECT at, kind, detail FROM events WHERE kind IN ({marks}) ORDER BY id DESC LIMIT 1"
        ))?;
        let mut rows = stmt.query(rusqlite::params_from_iter(kinds))?;
        Ok(match rows.next()? {
            Some(r) => Some(Event {
                at: r.get(0)?,
                kind: r.get(1)?,
                detail: r.get(2)?,
            }),
            None => None,
        })
    }
}

/// The codes [`Store::record_searchable`] writes under. They're the
/// pipeline's (`lodestar_pipeline::metric`, `lodestar_sources::Stage`):
/// the store keeps treating codes as opaque.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchableCodes {
    /// `cohort_hour.stage` for "searchable".
    pub stage: u8,
    /// `rollup_hour.metric` for torrents newly searchable, by event time
    /// (dim = content type code or [`UNCLASSIFIED`], key = 1 for imports).
    pub newly: u32,
    /// `rollup_hour.metric` for the time-to-searchable histogram, by
    /// discovery cohort (hour = cohort, key = [`log_bucket`] of seconds).
    pub delay: u32,
}

/// `rollup_hour.metric` of the funnel's transitions by event time (dim =
/// stage, key = reason). Persisted.
pub const FUNNEL_EVENTS: u32 = 14;

/// `cohort_hour.stage` for "harvested". Persisted.
pub const HARVESTED_STAGE: u8 = 1;

/// The `dim` of a torrent with no content type yet.
pub const UNCLASSIFIED: u32 = 255;

/// What one [`Store::record_searchable`] counted: the ids in
/// `(after, last_id]`, made searchable in `hour`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Searchable {
    pub after: i64,
    pub last_id: i64,
    pub hour: i64,
    /// Torrents in the range (ids with no row, deleted or never a
    /// torrent, aren't counted).
    pub torrents: u64,
    /// Of those, imported ([`crate::flags::IMPORTED`]).
    pub imported: u64,
    /// The earliest discovery cohort counted, if any: a reader that keeps
    /// old hours' sums learns what changed.
    pub first_cohort: Option<i64>,
}

/// What [`Store::rollup_sums`] groups by; the other columns of the
/// returned [`Counter`]s are 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollupBy {
    /// Nothing: one total (no row when there's nothing).
    Total,
    Hour,
    Dim,
    Key,
    HourDim,
    HourKey,
    /// (dim, key) over the range: a split by key (imports apart) without
    /// one row per hour.
    DimKey,
    /// Every (hour, dim, key) the metric has.
    All,
}

/// Adds without wrapping: SQL's `sum` refuses an overflow too.
pub(crate) fn add(to: &mut i64, value: i64) -> Result<()> {
    *to = to
        .checked_add(value)
        .ok_or(Error::Corrupt("an Insights count is too large to add up"))?;
    Ok(())
}

/// Sums by (dim, key).
type Cells = BTreeMap<(u32, i64), i64>;

/// Sums of one metric over `slots` (hours, or UTC days), one list for each
/// grouping in `bys`, in order. `sql` gives one slot's `(dim, key, value)`
/// rows for the parameters (slot, metric), in the primary key's order; a
/// returned row's `hour` is its slot times `hours`.
///
/// The slots are walked here and the rows added up as they come. In one
/// statement over all slots SQLite can't tell that the rows already arrive
/// in order, and sorted every row again to group them: most of a wide
/// range's time.
fn sums_by_slot<const N: usize>(
    conn: &Connection,
    sql: &str,
    metric: u32,
    slots: std::ops::Range<i64>,
    hours: i64,
    bys: [RollupBy; N],
) -> Result<[Vec<Counter>; N]> {
    let mut stmt = conn.prepare_cached(sql)?;
    // Each grouping's rows, and what the slot (or the whole range) adds up
    // to so far.
    let mut out: [(Vec<Counter>, Cells); N] = std::array::from_fn(|_| <_>::default());
    let row = |hour, dim, key, value| Counter {
        hour,
        metric,
        dim,
        key,
        value,
    };
    for slot in slots {
        let hour = slot * hours;
        let mut rows = stmt.query(params![slot, metric])?;
        while let Some(r) = rows.next()? {
            let (dim, key, value) = (r.get(0)?, r.get(1)?, r.get(2)?);
            for (by, (list, cells)) in bys.iter().zip(&mut out) {
                let cell = match by {
                    // One row each already.
                    RollupBy::All => {
                        list.push(row(hour, dim, key, value));
                        continue;
                    }
                    RollupBy::Total | RollupBy::Hour => (0, 0),
                    RollupBy::Dim | RollupBy::HourDim => (dim, 0),
                    RollupBy::Key | RollupBy::HourKey => (0, key),
                    RollupBy::DimKey => (dim, key),
                };
                add(cells.entry(cell).or_insert(0), value)?;
            }
        }
        for (by, (list, cells)) in bys.iter().zip(&mut out) {
            if matches!(by, RollupBy::Hour | RollupBy::HourDim | RollupBy::HourKey) {
                while let Some(((dim, key), value)) = cells.pop_first() {
                    list.push(row(hour, dim, key, value));
                }
            }
        }
    }
    let mut bys = bys.into_iter();
    Ok(out.map(|(mut list, cells)| {
        let total = bys.next() == Some(RollupBy::Total);
        list.extend(
            cells
                .into_iter()
                // Nothing at all and a total of 0 read the same.
                .filter(|&(_, value)| !total || value != 0)
                .map(|((dim, key), value)| row(0, dim, key, value)),
        );
        list
    }))
}

/// [`sums_by_slot`] over the primary key's `slot` column of `table`. SQL
/// adds up what no grouping keeps apart. One statement a slot, so all of them
/// in one snapshot: counts that a writer moves meanwhile are seen once.
pub(crate) fn table_sums<const N: usize>(
    store: &Store,
    (table, slot, hours): (&str, &str, i64),
    metric: u32,
    slots: std::ops::Range<i64>,
    bys: [RollupBy; N],
) -> Result<[Vec<Counter>; N]> {
    let (cols, tail) = grouped(&bys);
    let sql = slot_sql(table, slot, cols, tail);
    store.read_snapshot(|s| sums_by_slot(&s.conn, &sql, metric, slots, hours, bys))
}

/// The columns and the grouping one slot's SQL needs for `bys`.
pub(crate) fn grouped(bys: &[RollupBy]) -> (&'static str, &'static str) {
    use RollupBy::{Dim, Hour, HourDim, Total};
    if bys.iter().all(|b| matches!(b, Total | Hour)) {
        ("0, 0, sum(value)", "HAVING count(*) > 0")
    } else if bys
        .iter()
        .all(|b| matches!(b, Total | Hour | Dim | HourDim))
    {
        ("dim, 0, sum(value)", "GROUP BY dim ORDER BY dim")
    } else {
        ("dim, key, value", "ORDER BY dim, key")
    }
}

/// Cohort rows of a range of hours, in the primary key's order.
const COHORT_ROWS: &str = "SELECT cohort, source, stage, reason, count FROM cohort_hour
     WHERE cohort >= ?1 AND cohort < ?2 ORDER BY cohort, source, stage, reason";

/// `+ 0`: on a store with `ANALYZE` data, SQLite looks at a bare parameter's
/// value to choose a plan, and prepares the statement again for each new one.
pub(crate) fn slot_sql(table: &str, slot: &str, cols: &str, tail: &str) -> String {
    format!("SELECT {cols} FROM {table} WHERE {slot} = ?1 + 0 AND metric = ?2 + 0 {tail}")
}

/// Log buckets with consecutive edges a factor 1.1 apart, so a value
/// read back as its bucket's midpoint is within 5% (architecture §10.9.3:
/// "bucket resolution ≤ 10%"). Bucket 0 holds values up to 0; bucket
/// `b ≥ 1` holds `[1.1^(b-1), 1.1^b)`.
pub fn log_bucket(value: i64) -> i64 {
    if value <= 0 {
        return 0;
    }
    // The float estimate, then corrected against the exact edges, so a
    // value on an edge always lands in the bucket it starts.
    let mut b = ((value as f64).ln() / LOG_STEP.ln()).floor() as i64 + 1;
    while b > 1 && (value as f64) < log_bucket_bounds(b).0 {
        b -= 1;
    }
    while (value as f64) >= log_bucket_bounds(b).1 {
        b += 1;
    }
    b
}

const LOG_STEP: f64 = 1.1;

/// `[lo, hi)` of a [`log_bucket`]; `(0, 0)` for bucket 0 or below.
pub fn log_bucket_bounds(bucket: i64) -> (f64, f64) {
    if bucket <= 0 {
        return (0.0, 0.0);
    }
    let lo = LOG_STEP.powi((bucket - 1) as i32);
    (lo, lo * LOG_STEP)
}

/// Raises `index_watermark_hour` to `last_id` under `tx`, by the rules of
/// [`Store::record_index_watermark`]: both columns only grow, an id at or
/// below the highest recorded changes nothing, and an hour before the
/// latest is counted in the latest. Returns the hour written and the
/// highest id recorded before, or `None` if nothing changed.
///
/// At most `cap` ids above the highest recorded are covered: the id
/// written is returned too.
pub(crate) fn raise_watermark(
    tx: &Connection,
    hour: i64,
    last_id: i64,
    cap: i64,
) -> Result<Option<(i64, i64, i64)>> {
    let (max_hour, max_id): (i64, i64) = tx.query_row(
        "SELECT coalesce(max(hour), 0), coalesce(max(last_id), 0) FROM index_watermark_hour",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if last_id <= max_id {
        return Ok(None);
    }
    let last_id = last_id.min(max_id.saturating_add(cap));
    let hour = hour.max(max_hour).max(1);
    tx.execute(
        "INSERT INTO index_watermark_hour (hour, last_id) VALUES (?1, ?2)
         ON CONFLICT (hour) DO UPDATE SET last_id = excluded.last_id",
        params![hour, last_id],
    )?;
    Ok(Some((hour, max_id, last_id)))
}

/// What [`Store::record_searchable`] counts per torrent made searchable,
/// shared with a promotion's count ([`count_promoted`]) so both write
/// exactly the same rows.
#[derive(Default)]
pub(crate) struct Tally {
    newly: HashMap<(u32, i64), i64>,
    cohorts: HashMap<(i64, u8), i64>,
    delays: HashMap<(i64, i64), i64>,
    torrents: u64,
    imported: u64,
}

impl Tally {
    /// One torrent (its `torrents` columns) made searchable at `at`.
    fn add(
        &mut self,
        discovered_at: i64,
        source: Option<i64>,
        kind: Option<i64>,
        flags: i64,
        at: i64,
    ) -> Result<()> {
        let is_import = flags & crate::flags::IMPORTED != 0;
        self.torrents += 1;
        let dim = kind
            .and_then(|k| u32::try_from(k).ok())
            .filter(|&k| k < UNCLASSIFIED)
            .unwrap_or(UNCLASSIFIED);
        *self.newly.entry((dim, i64::from(is_import))).or_default() += 1;
        if is_import {
            self.imported += 1;
            return Ok(());
        }
        let Some(source) = source else {
            return Ok(());
        };
        let cohort = discovered_at.div_euclid(3600);
        *self
            .cohorts
            .entry((cohort, SourceId::from_sql(source)?.get()))
            .or_default() += 1;
        *self
            .delays
            .entry((cohort, log_bucket(at - discovered_at)))
            .or_default() += 1;
        Ok(())
    }

    /// Writes the counts, newly searchable in `hour`. Returns the
    /// earliest discovery cohort counted.
    fn write(self, tx: &Connection, hour: i64, codes: SearchableCodes) -> Result<Option<i64>> {
        let mut counters: Vec<Counter> = self
            .newly
            .into_iter()
            .map(|((dim, key), value)| Counter {
                hour,
                metric: codes.newly,
                dim,
                key,
                value,
            })
            .chain(
                self.delays
                    .into_iter()
                    .map(|((cohort, key), value)| Counter {
                        hour: cohort,
                        metric: codes.delay,
                        dim: 0,
                        key,
                        value,
                    }),
            )
            .collect();
        counters.sort_by_key(|c| (c.hour, c.metric, c.dim, c.key));
        let mut cohort_rows = Vec::with_capacity(self.cohorts.len());
        for ((cohort, source), count) in self.cohorts {
            cohort_rows.push(CohortCount {
                cohort,
                source: SourceId::from_sql(i64::from(source))?,
                stage: codes.stage,
                reason: 0,
                count,
            });
        }
        cohort_rows.sort_by_key(|c| (c.cohort, c.source));
        let first_cohort = cohort_rows.first().map(|c| c.cohort);
        write(tx, &counters, &cohort_rows, &[])?;
        // The imported total stays exact: these imports, in the same
        // transaction (the delete trigger takes them off again).
        if self.imported > 0 {
            tx.prepare_cached(
                "UPDATE insights_state SET value = value + ?1 WHERE key = 'imported'",
            )?
            .execute([self.imported as i64])?;
        }
        Ok(first_cohort)
    }
}

/// Counts a promoted torrent (`Store::promote`, SRC-2) as newly
/// searchable at `at`, inside the promotion's transaction, when its id is
/// at or below the searchable watermark: [`Store::record_searchable`]
/// counts only ids above it, so it never would, while V11's
/// `torrents_removed` trigger counts the torrent's later deletion. An id
/// above the watermark is left to `record_searchable`, which counts it
/// when the watermark passes it. Being in one transaction with the insert,
/// the check can't race `record_searchable` on another connection: one of
/// the two counts it, never both. Returns whether it counted.
pub(crate) fn count_promoted(
    tx: &Connection,
    id: i64,
    at: i64,
    codes: SearchableCodes,
) -> Result<bool> {
    let (max_hour, max_id): (i64, i64) = tx.query_row(
        "SELECT coalesce(max(hour), 0), coalesce(max(last_id), 0) FROM index_watermark_hour",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if id > max_id {
        return Ok(false);
    }
    let row: (i64, Option<i64>, Option<i64>, i64) = tx.query_row(
        "SELECT discovered_at, first_source, content_type, flags FROM torrents WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let mut tally = Tally::default();
    tally.add(row.0, row.1, row.2, row.3, at)?;
    // As `raise_watermark` picks the hour: never before the last one.
    let hour = at.div_euclid(3600).max(max_hour).max(1);
    tally.write(tx, hour, codes)?;
    Ok(true)
}

/// Ids one `record_searchable` transaction covers at most, so a large
/// range (the first start after an upgrade, a swap) never holds the write
/// lock for long.
pub(crate) const SEARCHABLE_CHUNK: i64 = 20_000;

/// Insights' write hook and read path (B11a): searchable time and the
/// Searchable stage, and the indexed reads the overview is built from.
impl Store {
    /// Records that every torrent id up to `last_id` was searchable at
    /// `at` (unix seconds), in `BEGIN IMMEDIATE` transactions of at most
    /// 20,000 ids each (so a large range never holds the write lock for
    /// long), each of which:
    /// - `index_watermark_hour` is raised as by
    ///   [`Store::record_index_watermark`];
    /// - each torrent with an id above the highest id recorded before (a
    ///   primary-key range: one commit's worth) is counted in
    ///   `codes.newly` at the hour written, by content type, imports
    ///   apart;
    /// - unless imported (imports never went through discovery, §10.9.3),
    ///   it's counted at `codes.stage` in its discovery cohort
    ///   (`discovered_at` hour, `first_source`), and its delay from
    ///   `discovered_at` to `at` in that cohort's `codes.delay` histogram.
    ///
    /// The lower end of the range is read from the table, not passed in,
    /// so a repeated call, or one after a call that failed, neither counts
    /// an id twice nor skips one. Ids at or below hour 0's (indexed before
    /// tracking) are never counted. A torrent with no `first_source`
    /// (stored before M1) has no cohort and is left out of the funnel.
    /// Returns `None` when `last_id` adds nothing.
    pub fn record_searchable(
        &mut self,
        last_id: i64,
        at: i64,
        codes: SearchableCodes,
    ) -> Result<Option<Searchable>> {
        if last_id < 0 {
            return Err(crate::Error::Invalid("last_id must not be negative"));
        }
        let mut total: Option<Searchable> = None;
        while let Some(r) = self.record_searchable_chunk(last_id, at, codes)? {
            total = Some(match total {
                None => r,
                Some(t) => Searchable {
                    after: t.after,
                    last_id: r.last_id,
                    hour: r.hour,
                    torrents: t.torrents + r.torrents,
                    imported: t.imported + r.imported,
                    first_cohort: match (t.first_cohort, r.first_cohort) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    },
                },
            });
            if r.last_id >= last_id {
                break;
            }
        }
        Ok(total)
    }

    /// One transaction of [`Store::record_searchable`]: at most
    /// [`SEARCHABLE_CHUNK`] ids.
    fn record_searchable_chunk(
        &mut self,
        last_id: i64,
        at: i64,
        codes: SearchableCodes,
    ) -> Result<Option<Searchable>> {
        let tx = crate::begin_write(&mut self.conn)?;
        let Some((hour, after, last_id)) =
            raise_watermark(&tx, at.div_euclid(3600), last_id, SEARCHABLE_CHUNK)?
        else {
            return Ok(None);
        };
        let mut tally = Tally::default();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT discovered_at, first_source, content_type, flags FROM torrents
                 WHERE id > ?1 AND id <= ?2",
            )?;
            let mut rows = stmt.query(params![after, last_id])?;
            while let Some(r) = rows.next()? {
                tally.add(r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, at)?;
            }
        }
        let (torrents, imported) = (tally.torrents, tally.imported);
        let first_cohort = tally.write(&tx, hour, codes)?;
        tx.commit()?;
        Ok(Some(Searchable {
            after,
            last_id,
            hour,
            torrents,
            imported,
            first_cohort,
        }))
    }

    /// Adds `counters` to `rollup_hour` in one transaction, outside the
    /// writer's batches (Insights' coverage counters).
    pub fn add_counters(&mut self, counters: &[Counter]) -> Result<()> {
        if counters.is_empty() {
            return Ok(());
        }
        let tx = crate::begin_write(&mut self.conn)?;
        write(&tx, counters, &[], &[])?;
        tx.commit()?;
        Ok(())
    }

    /// Sets gauges in `rollup_hour`: each row replaces the value at its
    /// key instead of adding to it (Insights' hourly snapshots: the last
    /// write in an hour is the hour's value).
    pub fn set_gauges(&mut self, gauges: &[Counter]) -> Result<()> {
        if gauges.is_empty() {
            return Ok(());
        }
        let tx = crate::begin_write(&mut self.conn)?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO rollup_hour (hour, metric, dim, key, value) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT DO UPDATE SET value = excluded.value",
            )?;
            for g in gauges {
                stmt.execute(params![g.hour, g.metric, g.dim, g.key, g.value])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Runs `f` inside one read transaction, so every query in it sees
    /// the same snapshot. Inside a transaction already, it just runs `f`.
    pub fn read_snapshot<T>(&self, f: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        if !self.conn.is_autocommit() {
            return f(self);
        }
        self.conn.execute_batch("BEGIN DEFERRED")?;
        let out = f(self);
        // A read transaction has nothing to keep: end it either way.
        let end = self
            .conn
            .execute_batch(if out.is_ok() { "COMMIT" } else { "ROLLBACK" });
        let out = out?;
        end?;
        Ok(out)
    }

    /// Sums of one metric over hours in `from..to`, grouped `by`, in
    /// order. One primary-key seek per hour (`hour = ? AND metric = ?`),
    /// so the cost follows the hours and that metric's rows, not every
    /// metric's. Rows are added up as they come (`sums_by_slot`).
    pub fn rollup_sums(
        &self,
        metric: u32,
        from: i64,
        to: i64,
        by: RollupBy,
    ) -> Result<Vec<Counter>> {
        let [sums] = self.rollup_sums_each(metric, from, to, [by])?;
        Ok(sums)
    }

    /// [`Store::rollup_sums`] for several groupings at once, read once.
    pub fn rollup_sums_each<const N: usize>(
        &self,
        metric: u32,
        from: i64,
        to: i64,
        bys: [RollupBy; N],
    ) -> Result<[Vec<Counter>; N]> {
        table_sums(self, ("rollup_hour", "hour", 1), metric, from..to, bys)
    }

    /// The funnel for cohorts in `from..to`, summed over buckets of
    /// `grain` hours (aligned to multiples of `grain`; 24 gives UTC days):
    /// each row's `cohort` is its bucket's first hour.
    pub fn cohort_sums(&self, from: i64, to: i64, grain: i64) -> Result<Vec<CohortCount>> {
        let grain = grain.max(1);
        // Rows come in the primary key's order, so a bucket's rows are
        // together: they add up here, where SQL would sort them all again.
        let mut stmt = self.conn.prepare_cached(COHORT_ROWS)?;
        let mut rows = stmt.query(params![from.max(0), to])?;
        let mut out = Vec::new();
        let mut bucket = None;
        let mut cells: BTreeMap<(i64, u8, u8), i64> = BTreeMap::new();
        let mut close = |bucket: Option<i64>, cells: &mut BTreeMap<_, _>| -> Result<()> {
            for ((source, stage, reason), count) in std::mem::take(cells) {
                out.push(CohortCount {
                    cohort: bucket.unwrap_or(0),
                    source: SourceId::from_sql(source)?,
                    stage,
                    reason,
                    count,
                });
            }
            Ok(())
        };
        while let Some(r) = rows.next()? {
            let at = r.get::<_, i64>(0)? / grain * grain;
            if bucket != Some(at) {
                close(bucket, &mut cells)?;
                bucket = Some(at);
            }
            add(
                cells.entry((r.get(1)?, r.get(2)?, r.get(3)?)).or_insert(0),
                r.get(4)?,
            )?;
        }
        close(bucket, &mut cells)?;
        Ok(out)
    }

    /// The earliest hour any rollup or cohort row holds, hourly or daily
    /// (a day's first hour), if any: the start of the "all" range. Four
    /// primary-key ends.
    pub fn first_rollup_hour(&self) -> Result<Option<i64>> {
        Ok(self.conn.query_row(
            "SELECT min(coalesce((SELECT min(hour) FROM rollup_hour WHERE hour > 0), 1 << 62),
                        coalesce((SELECT min(cohort) FROM cohort_hour WHERE cohort > 0), 1 << 62),
                        coalesce((SELECT min(day) * 24 FROM rollup_day WHERE day > 0), 1 << 62),
                        coalesce((SELECT min(day) * 24 FROM cohort_day WHERE day > 0), 1 << 62))",
            [],
            |r| r.get::<_, i64>(0),
        )?)
        .map(|h| (h < 1 << 62).then_some(h))
    }

    /// The newest event of one of `kinds` before `at`, if any (the state
    /// a range starts in: paused or running). It walks the events back
    /// from `at`.
    pub fn last_event_before(&self, kinds: &[u32], at: i64) -> Result<Option<Event>> {
        if kinds.is_empty() {
            return Ok(None);
        }
        let marks = vec!["?"; kinds.len()].join(", ");
        let mut stmt = self.conn.prepare(&format!(
            "SELECT at, kind, detail FROM events WHERE at < ? AND kind IN ({marks})
             ORDER BY at DESC, id DESC LIMIT 1"
        ))?;
        let params = std::iter::once(at).chain(kinds.iter().map(|&k| i64::from(k)));
        let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
        Ok(match rows.next()? {
            Some(r) => Some(Event {
                at: r.get(0)?,
                kind: r.get(1)?,
                detail: r.get(2)?,
            }),
            None => None,
        })
    }

    /// How many torrents up to the highest id `index_watermark_hour`
    /// records (searchable) have `flag` set. A scan of `torrents`: for a
    /// count taken once at start (Insights' imported total), never on the
    /// read path.
    pub fn count_flagged_searchable(&self, flag: i64) -> Result<u64> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM torrents WHERE flags & ?1 != 0
             AND id <= (SELECT coalesce(max(last_id), 0) FROM index_watermark_hour)",
            [flag],
            |r| r.get::<_, i64>(0),
        )? as u64)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::flags;

    const CODES: SearchableCodes = SearchableCodes {
        stage: 5,
        newly: 10,
        delay: 11,
    };
    const H: i64 = 490_000;

    fn store() -> Store {
        Store::open_in_memory(crate::StoreConfig::default()).unwrap()
    }

    /// A torrent row with what `record_searchable` reads.
    fn torrent(
        s: &Store,
        id: i64,
        discovered_at: i64,
        source: Option<i64>,
        kind: Option<i64>,
        fl: i64,
    ) {
        s.conn
            .execute(
                "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                     file_count, info_size, flags, discovered_at, metadata_at, last_seen_at,
                     first_source, content_type)
                 VALUES (?1, ?2, 'x', 0, 0, 0, 0, 0, ?3, ?4, ?4, ?4, ?5, ?6)",
                params![
                    id,
                    id.to_be_bytes().repeat(3)[..20].to_vec(),
                    fl,
                    discovered_at,
                    source,
                    kind
                ],
            )
            .unwrap();
    }

    fn searchable_cohorts(s: &Store) -> Vec<(i64, i64, i64)> {
        let mut stmt = s
            .conn
            .prepare(
                "SELECT cohort, source, count FROM cohort_hour WHERE stage = 5 AND reason = 0
                 ORDER BY cohort, source",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The independent count: every non-imported torrent with a source
    /// above hour 0's id and up to the watermark, by cohort and source.
    fn counted_by_sql(s: &Store) -> Vec<(i64, i64, i64)> {
        let mut stmt = s
            .conn
            .prepare(
                "SELECT discovered_at / 3600, first_source, count(*) FROM torrents
                 WHERE flags & ?1 = 0 AND first_source IS NOT NULL
                   AND id > (SELECT last_id FROM index_watermark_hour WHERE hour = 0)
                   AND id <= (SELECT max(last_id) FROM index_watermark_hour)
                 GROUP BY 1, 2 ORDER BY 1, 2",
            )
            .unwrap();
        stmt.query_map([flags::IMPORTED], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// Newly searchable per hour, against each id's first covering
    /// watermark row (architecture §10.17).
    fn newly_by_sql(s: &Store) -> Vec<(i64, i64)> {
        let mut stmt = s
            .conn
            .prepare(
                "SELECT (SELECT hour FROM index_watermark_hour w WHERE w.last_id >= t.id
                         ORDER BY w.last_id LIMIT 1) AS h, count(*)
                 FROM torrents t WHERE h > 0 GROUP BY h ORDER BY h",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn newly_rolled(s: &Store) -> Vec<(i64, i64)> {
        s.rollup_sums(CODES.newly, H - 10, H + 100, RollupBy::Hour)
            .unwrap()
            .into_iter()
            .map(|c| (c.hour, c.value))
            .collect()
    }

    #[test]
    fn searchable_counts_reconcile_and_repeat_nothing() {
        let mut s = store();
        // Ids 1–2 were indexed before tracking (hour 0).
        torrent(&s, 1, H * 3600, Some(0), Some(0), 0);
        torrent(&s, 2, H * 3600, Some(0), Some(0), 0);
        s.conn
            .execute(
                "UPDATE index_watermark_hour SET last_id = 2 WHERE hour = 0",
                [],
            )
            .unwrap();
        torrent(&s, 3, H * 3600 + 10, Some(0), Some(0), 0);
        torrent(&s, 4, (H + 1) * 3600, Some(1), None, 0);
        torrent(&s, 5, (H + 1) * 3600, Some(1), Some(3), flags::IMPORTED);
        torrent(&s, 6, (H + 1) * 3600, None, Some(3), 0);
        // Id 7 is missing (an unverified item's id, or deleted).
        torrent(&s, 8, (H + 2) * 3600, Some(0), Some(11), 0);

        let at = (H + 2) * 3600 + 100;
        let r = s.record_searchable(6, at, CODES).unwrap().unwrap();
        assert_eq!(
            r,
            Searchable {
                after: 2,
                last_id: 6,
                hour: H + 2,
                torrents: 4,
                imported: 1,
                first_cohort: Some(H),
            }
        );
        // The same range again, or a lower one: nothing.
        assert_eq!(s.record_searchable(6, at, CODES).unwrap(), None);
        assert_eq!(s.record_searchable(4, at + 5, CODES).unwrap(), None);
        let before = (searchable_cohorts(&s), newly_rolled(&s));
        assert_eq!(s.record_searchable(6, at + 9, CODES).unwrap(), None);
        assert_eq!((searchable_cohorts(&s), newly_rolled(&s)), before);
        // A clock set back counts in the latest hour.
        let r = s.record_searchable(8, at - 7200, CODES).unwrap().unwrap();
        assert_eq!((r.after, r.hour, r.torrents), (6, H + 2, 1));

        assert_eq!(searchable_cohorts(&s), counted_by_sql(&s));
        assert_eq!(
            searchable_cohorts(&s),
            [(H, 0, 1), (H + 1, 1, 1), (H + 2, 0, 1)]
        );
        assert_eq!(newly_rolled(&s), newly_by_sql(&s));
        // By content type: unclassified apart, imports under key 1.
        let by_dim: Vec<_> = s
            .rollup_sums(CODES.newly, H - 10, H + 100, RollupBy::Dim)
            .unwrap()
            .into_iter()
            .map(|c| (c.dim, c.value))
            .collect();
        assert_eq!(by_dim, [(0, 1), (3, 2), (11, 1), (UNCLASSIFIED, 1)]);
        let imports: i64 = s
            .rollup_sums(CODES.newly, H - 10, H + 100, RollupBy::Key)
            .unwrap()
            .iter()
            .filter(|c| c.key == 1)
            .map(|c| c.value)
            .sum();
        assert_eq!(imports, 1);
        // Delays per cohort: id 3 waited 2 h less 10 s… plus 100 s.
        let delays = s.rollup_sums(CODES.delay, H, H + 1, RollupBy::Key).unwrap();
        assert_eq!(delays.len(), 1);
        let (lo, hi) = log_bucket_bounds(delays[0].key);
        assert!((lo..hi).contains(&((2 * 3600 + 90) as f64)));
        assert_eq!(s.index_watermarks(1, H + 10).unwrap(), [(0, 2), (H + 2, 8)]);
        assert!(s.record_searchable(-1, at, CODES).is_err());
    }

    /// A range wider than one transaction's chunk is counted in full.
    #[test]
    fn a_wide_range_is_recorded_in_chunks() {
        let mut s = store();
        let n = SEARCHABLE_CHUNK * 2 + 7;
        let tx = s.conn.transaction().unwrap();
        for id in 1..=n {
            tx.execute(
                "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                     file_count, info_size, flags, discovered_at, metadata_at, last_seen_at,
                     first_source, content_type)
                 VALUES (?1, ?2, 'x', 0, 0, 0, 0, 0, 0, ?3, ?3, ?3, 0, 0)",
                params![id, id.to_be_bytes().repeat(3)[..20].to_vec(), H * 3600],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let r = s
            .record_searchable(n, H * 3600 + 60, CODES)
            .unwrap()
            .unwrap();
        assert_eq!((r.after, r.last_id, r.torrents), (0, n, n as u64));
        assert_eq!(r.first_cohort, Some(H));
        assert_eq!(searchable_cohorts(&s), [(H, 0, n)]);
        assert_eq!(s.index_watermarks(H, H).unwrap(), [(0, 0), (H, n)]);
    }

    #[test]
    fn searchable_counts_follow_many_commits() {
        let mut s = store();
        let mut id = 0;
        for commit in 0..40i64 {
            for k in 0..(commit % 7) {
                id += 1;
                let disc = (H + commit / 3) * 3600 + k * 60;
                torrent(
                    &s,
                    id,
                    disc,
                    Some(k % 3),
                    Some(k % 12),
                    if k == 5 { flags::IMPORTED } else { 0 },
                );
            }
            s.record_searchable(id, (H + commit / 2) * 3600 + 30, CODES)
                .unwrap();
        }
        assert_eq!(searchable_cohorts(&s), counted_by_sql(&s));
        assert_eq!(newly_rolled(&s), newly_by_sql(&s));
        let total: i64 = newly_rolled(&s).iter().map(|r| r.1).sum();
        assert_eq!(total, id);
    }

    #[derive(Debug, Clone)]
    enum Op {
        Raise(i64, i64),
    }

    proptest! {
        /// `record_searchable`'s watermark upsert keeps
        /// `record_index_watermark`'s rules exactly.
        #[test]
        fn watermark_rules_match(ops in proptest::collection::vec(
            (1i64..20, 0i64..60).prop_map(|(h, id)| Op::Raise(h, id)), 0..30)
        ) {
            let (mut a, mut b) = (store(), store());
            for Op::Raise(hour, id) in ops {
                let wrote = a.record_index_watermark(hour, id).unwrap();
                let r = b.record_searchable(id, hour * 3600 + 59, CODES).unwrap();
                prop_assert_eq!(wrote, r.is_some());
            }
            prop_assert_eq!(a.index_watermarks(0, 100).unwrap(), b.index_watermarks(0, 100).unwrap());
        }

        /// Every value falls inside its bucket, buckets never go down,
        /// and a bucket's midpoint is within 5% of anything in it.
        #[test]
        fn log_buckets_hold_their_values(v in 1i64..(1 << 40)) {
            let b = log_bucket(v);
            let (lo, hi) = log_bucket_bounds(b);
            prop_assert!(lo <= v as f64 && (v as f64) < hi, "{} in [{}, {})", v, lo, hi);
            prop_assert!(log_bucket(v + 1) >= b);
            let mid = (lo * hi).sqrt();
            prop_assert!(((mid - v as f64) / v as f64).abs() <= 0.05);
        }
    }

    #[test]
    fn log_bucket_edges() {
        assert_eq!(log_bucket(0), 0);
        assert_eq!(log_bucket(-5), 0);
        assert_eq!(log_bucket(1), 1);
        assert_eq!(log_bucket_bounds(0), (0.0, 0.0));
        assert!(log_bucket(i64::MAX) > log_bucket(1 << 40));
    }

    #[test]
    fn sums_group_as_asked() {
        let mut s = store();
        let c = |hour, metric, dim, key, value| Counter {
            hour,
            metric,
            dim,
            key,
            value,
        };
        s.add_counters(&[
            c(H, 4, 0, 0, 3),
            c(H, 4, 1, 0, 2),
            c(H + 2, 4, 0, 1, 5),
            c(H + 2, 9, 0, 0, 100),
            c(H + 5, 4, 0, 0, 7),
        ])
        .unwrap();
        s.add_counters(&[c(H, 4, 0, 0, 1)]).unwrap();
        // Gauges replace, counters add.
        s.set_gauges(&[c(H + 7, 13, 0, 0, 50)]).unwrap();
        s.set_gauges(&[c(H + 7, 13, 0, 0, 42)]).unwrap();
        assert_eq!(
            s.rollup_sums(13, H, H + 8, RollupBy::Total).unwrap()[0].value,
            42
        );
        let pick = |by| -> Vec<(i64, u32, i64, i64)> {
            s.rollup_sums(4, H, H + 5, by)
                .unwrap()
                .into_iter()
                .map(|c| (c.hour, c.dim, c.key, c.value))
                .collect()
        };
        assert_eq!(pick(RollupBy::Total), [(0, 0, 0, 11)]);
        assert_eq!(pick(RollupBy::Hour), [(H, 0, 0, 6), (H + 2, 0, 0, 5)]);
        assert_eq!(pick(RollupBy::Dim), [(0, 0, 0, 9), (0, 1, 0, 2)]);
        assert_eq!(pick(RollupBy::Key), [(0, 0, 0, 6), (0, 0, 1, 5)]);
        assert_eq!(
            pick(RollupBy::HourDim),
            [(H, 0, 0, 4), (H, 1, 0, 2), (H + 2, 0, 0, 5)]
        );
        assert_eq!(pick(RollupBy::HourKey), [(H, 0, 0, 6), (H + 2, 0, 1, 5)]);
        assert_eq!(
            pick(RollupBy::All),
            [(H, 0, 0, 4), (H, 1, 0, 2), (H + 2, 0, 1, 5)]
        );
        assert!(
            s.rollup_sums(4, H + 6, H + 9, RollupBy::Total)
                .unwrap()
                .is_empty()
        );
        assert!(
            s.rollup_sums(4, H + 9, H, RollupBy::Hour)
                .unwrap()
                .is_empty()
        );
        assert_eq!(s.first_rollup_hour().unwrap(), Some(H));
    }

    #[test]
    fn cohorts_sum_into_buckets() {
        let mut s = store();
        let src = SourceId::from_sql(0).unwrap();
        let row = |cohort, stage, reason, count| CohortCount {
            cohort,
            source: src,
            stage,
            reason,
            count,
        };
        let day = H / 24 * 24;
        s.write(&crate::WriteBatch {
            cohorts: &[
                row(day + 1, 1, 0, 10),
                row(day + 23, 1, 0, 5),
                row(day + 24, 1, 0, 2),
                row(day + 2, 6, 3, 1),
            ],
            ..crate::WriteBatch::default()
        })
        .unwrap();
        let got: Vec<_> = s
            .cohort_sums(day, day + 48, 24)
            .unwrap()
            .into_iter()
            .map(|c| (c.cohort, c.stage, c.reason, c.count))
            .collect();
        assert_eq!(got, [(day, 1, 0, 15), (day, 6, 3, 1), (day + 24, 1, 0, 2)]);
        assert_eq!(s.cohort_sums(day, day + 48, 1).unwrap().len(), 4);
        assert_eq!(s.first_rollup_hour().unwrap(), Some(day + 1));
        assert_eq!(store().first_rollup_hour().unwrap(), None);
    }

    #[test]
    fn events_before_a_time() {
        let mut s = store();
        let e = |at, kind| Event {
            at,
            kind,
            detail: String::new(),
        };
        s.write(&crate::WriteBatch {
            events: &[e(10, 3), e(20, 1), e(30, 4), e(40, 3)],
            ..crate::WriteBatch::default()
        })
        .unwrap();
        let at = |t| {
            s.last_event_before(&[3, 4], t)
                .unwrap()
                .map(|e| (e.at, e.kind))
        };
        assert_eq!(at(10), None);
        assert_eq!(at(25), Some((10, 3)));
        assert_eq!(at(31), Some((30, 4)));
        assert_eq!(at(1000), Some((40, 3)));
        assert_eq!(s.last_event_before(&[], 1000).unwrap(), None);
    }

    #[test]
    fn a_snapshot_reads_one_state() {
        let s = store();
        torrent(&s, 1, 0, None, None, flags::IMPORTED);
        torrent(&s, 2, 0, None, None, 0);
        let n = |s: &Store| {
            s.read_snapshot(|s| s.read_snapshot(|s| s.count_flagged_searchable(flags::IMPORTED)))
                .unwrap()
        };
        assert_eq!(n(&s), 0, "nothing searchable yet");
        s.conn
            .execute("UPDATE index_watermark_hour SET last_id = 2", [])
            .unwrap();
        assert_eq!(n(&s), 1);
        assert!(s.conn.is_autocommit(), "the transaction ended");
        let failed: Result<()> = s.read_snapshot(|_| Err(crate::Error::Invalid("x")));
        assert!(failed.is_err());
        assert!(s.conn.is_autocommit());
    }

    /// What `rollup_sums`, `rollup_day_sums` and `cohort_sums` asked SQLite
    /// before they added up in Rust, kept as the measure of the new ones.
    mod in_sql {
        use super::*;

        pub fn rollup(
            s: &Store,
            (table, slot, hours): (&str, &str, i64),
            metric: u32,
            (from, to): (i64, i64),
            by: RollupBy,
        ) -> rusqlite::Result<Vec<Counter>> {
            let (cols, group) = match by {
                RollupBy::Total => ("0, 0, 0", ""),
                RollupBy::Hour => ("at, 0, 0", "GROUP BY at ORDER BY at"),
                RollupBy::Dim => ("0, dim, 0", "GROUP BY dim ORDER BY dim"),
                RollupBy::Key => ("0, 0, key", "GROUP BY key ORDER BY key"),
                RollupBy::HourDim => ("at, dim, 0", "GROUP BY at, dim ORDER BY at, dim"),
                RollupBy::HourKey => ("at, 0, key", "GROUP BY at, key ORDER BY at, key"),
                RollupBy::DimKey => ("0, dim, key", "GROUP BY dim, key ORDER BY dim, key"),
                RollupBy::All => (
                    "at, dim, key",
                    "GROUP BY at, dim, key ORDER BY at, dim, key",
                ),
            };
            let mut stmt = s.conn.prepare(&format!(
                "WITH RECURSIVE h(x) AS (
                     SELECT ?1 WHERE ?1 < ?2
                     UNION ALL SELECT x + 1 FROM h WHERE x + 1 < ?2),
                 r AS (SELECT {slot} * {hours} AS at, dim, key, value
                       FROM h CROSS JOIN {table} WHERE {slot} = h.x AND metric = ?3)
                 SELECT {cols}, sum(value) FROM r {group}"
            ))?;
            let rows = stmt.query_map(params![from, to, metric], |r| {
                Ok(Counter {
                    hour: r.get(0)?,
                    metric,
                    dim: r.get(1)?,
                    key: r.get(2)?,
                    value: r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                })
            })?;
            rows.filter(|c| by != RollupBy::Total || !matches!(c, Ok(c) if c.value == 0))
                .collect()
        }

        pub fn cohorts(s: &Store, from: i64, to: i64, grain: i64) -> Vec<CohortCount> {
            let mut stmt = s
                .conn
                .prepare(
                    "SELECT (cohort / ?3) * ?3 AS b, source, stage, reason, sum(count)
                     FROM cohort_hour WHERE cohort >= ?1 AND cohort < ?2
                     GROUP BY b, source, stage, reason ORDER BY b, source, stage, reason",
                )
                .unwrap();
            stmt.query_map(params![from.max(0), to, grain.max(1)], |r| {
                Ok(CohortCount {
                    cohort: r.get(0)?,
                    source: SourceId::from_sql(r.get(1)?).unwrap(),
                    stage: r.get(2)?,
                    reason: r.get(3)?,
                    count: r.get(4)?,
                })
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
        }
    }

    const EVERY: [RollupBy; 8] = [
        RollupBy::Total,
        RollupBy::Hour,
        RollupBy::Dim,
        RollupBy::Key,
        RollupBy::HourDim,
        RollupBy::HourKey,
        RollupBy::DimKey,
        RollupBy::All,
    ];

    /// Every reading of the range, the new way and the old: the same rows
    /// in the same order. Returns how many rows were compared.
    fn same_as_in_sql(s: &Store, from: i64, to: i64) -> usize {
        let mut n = 0;
        // 9 has no rows at all, and 12 adds up to 0.
        for metric in [1, 4, 9, 10, 11, 12, 14] {
            let (d0, d1) = (from.div_euclid(24), to.div_euclid(24));
            for by in EVERY {
                let hours = s.rollup_sums(metric, from, to, by).unwrap();
                let days = s.rollup_day_sums(metric, d0, d1, by).unwrap();
                let at = format!("metric {metric}, {from}..{to}, {by:?}");
                assert_eq!(
                    hours,
                    in_sql::rollup(s, ("rollup_hour", "hour", 1), metric, (from, to), by).unwrap(),
                    "{at}"
                );
                assert_eq!(
                    days,
                    in_sql::rollup(s, ("rollup_day", "day", 24), metric, (d0, d1), by).unwrap(),
                    "days, {at}"
                );
                n += hours.len() + days.len();
            }
            // Read once for all of them, and for the pair the overview asks.
            let all = s.rollup_sums_each(metric, from, to, EVERY).unwrap();
            for (by, got) in EVERY.into_iter().zip(all) {
                assert_eq!(got, s.rollup_sums(metric, from, to, by).unwrap(), "{by:?}");
            }
        }
        for grain in [-1, 0, 1, 7, 24] {
            let got = s.cohort_sums(from, to, grain).unwrap();
            assert_eq!(
                got,
                in_sql::cohorts(s, from, to, grain),
                "{from}..{to} by {grain}"
            );
            n += got.len();
        }
        n
    }

    /// A made-up year, random with a fixed seed: hours and days without a
    /// row, counts below 0 and at 0, dims and keys that come and go. Read
    /// before and after a compaction and a restart, with the open hour
    /// growing in between.
    #[test]
    fn sums_are_what_sql_gave() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("insights.db");
        let mut s = Store::open(&path, crate::StoreConfig::default()).unwrap();
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = |n: u64| {
            // splitmix64
            seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            (z ^ (z >> 31)) % n
        };
        let open = H.div_euclid(24) * 24 + 13;
        let mut hour = |h: i64, counters: &mut Vec<Counter>, cohorts: &mut Vec<CohortCount>| {
            for metric in [1, 4, 10, 11, 14] {
                for _ in 0..next(6) {
                    counters.push(Counter {
                        hour: h,
                        metric,
                        dim: [0, 1, 2, 7, u32::MAX][next(5) as usize],
                        key: [i64::MIN, -3, 0, 1, 40, i64::MAX][next(6) as usize],
                        value: [0, 1, 1, 9, 1 << 40, -2][next(6) as usize],
                    });
                }
            }
            for _ in 0..next(5) {
                cohorts.push(CohortCount {
                    cohort: h,
                    source: SourceId::from_sql(next(3) as i64).unwrap(),
                    stage: next(7) as u8,
                    reason: next(3) as u8,
                    count: 1 + next(50) as i64,
                });
            }
        };
        let mut write = |hours: std::ops::Range<i64>, s: &mut Store| {
            let (mut counters, mut cohorts) = (Vec::new(), Vec::new());
            for h in hours {
                // Ten days off, a night off every week, and any hour now and then.
                let day = h.div_euclid(24);
                if day % 97 < 10 || (day % 7 == 0 && h % 24 < 9) || h % 31 == 0 {
                    continue;
                }
                hour(h, &mut counters, &mut cohorts);
            }
            assert!(!counters.is_empty());
            s.write(&crate::WriteBatch {
                counters: &counters,
                cohorts: &cohorts,
                ..crate::WriteBatch::default()
            })
            .unwrap();
        };
        write(open - 365 * 24..open + 1, &mut s);
        // Two counts that cancel out, and an hour before 1970, which only
        // a wrong clock gives.
        let odd = |hour, metric, value| Counter {
            hour,
            metric,
            dim: 0,
            key: 0,
            value,
        };
        s.write(&crate::WriteBatch {
            counters: &[odd(open, 12, 5), odd(open - 1, 12, -5), odd(-5, 4, 1)],
            cohorts: &[CohortCount {
                cohort: -5,
                source: SourceId::from_sql(0).unwrap(),
                stage: 1,
                reason: 0,
                count: 3,
            }],
            ..crate::WriteBatch::default()
        })
        .unwrap();
        let ranges = [
            (open - 23, open + 1),
            (open - 7 * 24, open + 1),
            (open - 30 * 24, open + 1),
            (open - 365 * 24, open + 24),
            // On, just before and just after a day's boundary.
            (open - 13 - 24, open - 13),
            (open - 13 - 25, open - 14),
            (open - 13 - 23, open - 12),
            // One hour, none, and the wrong way round.
            (open, open + 1),
            (open, open),
            (open + 1, open - 40),
            (-30, 5),
            (0, 1 << 11),
        ];
        let all =
            |s: &Store| -> usize { ranges.iter().map(|&(a, b)| same_as_in_sql(s, a, b)).sum() };
        assert!(all(&s) > 100_000);
        // The open hour grows, the program stops and starts within it, and
        // the next one begins.
        write(open..open + 1, &mut s);
        drop(s);
        let mut s = Store::open(&path, crate::StoreConfig::default()).unwrap();
        write(open..open + 1, &mut s);
        write(open + 1..open + 2, &mut s);
        // Older days move to the day tables; late counts stay hourly.
        let done = s
            .compact_rollups(crate::CompactOptions {
                now: open * 3600,
                keep_days: 30,
                hold_from_day: None,
                budget: std::time::Duration::from_secs(600),
                kind: &|_| Some(crate::Aggregation::Sum),
            })
            .unwrap();
        assert!(done.done && done.days > 200, "{done:?}");
        write(open - 200 * 24..open - 198 * 24, &mut s);
        assert!(all(&s) > 50_000);
    }

    /// `ANALYZE` data (Lodestar never makes any, but opens a store that has
    /// it) must not have each slot's statement prepared again.
    #[test]
    fn a_store_with_analyze_data_keeps_its_statements() {
        let mut s = store();
        let rows: Vec<Counter> = (0..4000)
            .map(|i| Counter {
                hour: H - i / 40,
                metric: 1 + (i % 4) as u32,
                dim: 0,
                key: i % 40,
                value: 1,
            })
            .collect();
        s.add_counters(&rows).unwrap();
        s.conn.execute_batch("ANALYZE").unwrap();
        for by in EVERY {
            assert!(!s.rollup_sums(2, H - 99, H + 1, by).unwrap().is_empty());
            let (cols, tail) = grouped(&[by]);
            let sql = slot_sql("rollup_hour", "hour", cols, tail);
            let stmt = s.conn.prepare_cached(&sql).unwrap();
            let count = |of| stmt.get_status(of);
            assert!(count(rusqlite::StatementStatus::Run) >= 100, "{by:?}");
            assert_eq!(count(rusqlite::StatementStatus::RePrepare), 0, "{by:?}");
        }
    }

    /// A total beside a writer that moves counts between hours, or days, is
    /// what one moment held.
    #[test]
    fn a_sum_is_of_one_moment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("insights.db");
        let mut w = Store::open(&path, crate::StoreConfig::default()).unwrap();
        let r = Store::open(&path, crate::StoreConfig::default()).unwrap();
        let row = |hour, value| Counter {
            hour,
            metric: 1,
            dim: 0,
            key: 0,
            value,
        };
        let day = H.div_euclid(24);
        w.add_counters(&(0..200).map(|i| row(H + i, 10)).collect::<Vec<_>>())
            .unwrap();
        w.conn
            .execute_batch(&format!(
                "INSERT INTO rollup_day SELECT hour - {H} + {day}, metric, dim, key, value FROM rollup_hour"
            ))
            .unwrap();
        let done = std::sync::atomic::AtomicBool::new(false);
        let moved = std::sync::atomic::AtomicUsize::new(0);
        let relaxed = std::sync::atomic::Ordering::Relaxed;
        std::thread::scope(|t| {
            t.spawn(|| {
                let mut sign = 1;
                while !done.load(relaxed) {
                    w.add_counters(&[row(H, sign), row(H + 199, -sign)]).unwrap();
                    w.conn
                        .execute(
                            "UPDATE rollup_day SET value = value + iif(day = ?1, ?3, -?3) WHERE day IN (?1, ?2)",
                            params![day, day + 199, sign],
                        )
                        .unwrap();
                    sign = -sign;
                    moved.fetch_add(1, relaxed);
                }
            });
            // Ends the writer when a check fails, too.
            struct End<'a>(&'a std::sync::atomic::AtomicBool);
            impl Drop for End<'_> {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            let _end = End(&done);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
            let mut reads = 0;
            while reads < 300 || moved.load(relaxed) < 50 {
                assert!(
                    std::time::Instant::now() < until,
                    "the writer never moved a count"
                );
                let hours = r.rollup_sums(1, H, H + 200, RollupBy::Total).unwrap();
                let days = r
                    .rollup_day_sums(1, day, day + 200, RollupBy::Total)
                    .unwrap();
                assert_eq!(
                    (hours[0].value, days[0].value),
                    (2000, 2000),
                    "read {reads}"
                );
                reads += 1;
            }
        });
    }

    /// SQL's `sum` refuses to add past the end of an integer, and so does
    /// this: an error, never a wrong figure.
    #[test]
    fn a_sum_too_large_is_an_error() {
        let mut s = store();
        let row = |hour, key, value| Counter {
            hour,
            metric: 4,
            dim: 0,
            key,
            value,
        };
        s.add_counters(&[row(H, 0, i64::MAX), row(H + 1, 0, 1)])
            .unwrap();
        let sql = |by| in_sql::rollup(&s, ("rollup_hour", "hour", 1), 4, (H, H + 2), by);
        for by in EVERY {
            let got = s.rollup_sums(4, H, H + 2, by);
            assert_eq!(got.is_ok(), sql(by).is_ok(), "{by:?}");
            assert_eq!(
                got.is_ok(),
                matches!(
                    by,
                    RollupBy::Hour | RollupBy::HourDim | RollupBy::HourKey | RollupBy::All
                )
            );
        }
        let huge = |cohort| CohortCount {
            cohort,
            source: SourceId::from_sql(0).unwrap(),
            stage: 1,
            reason: 0,
            count: i64::MAX,
        };
        let day = H.div_euclid(24) * 24;
        s.write(&crate::WriteBatch {
            cohorts: &[huge(day), huge(day + 1)],
            ..crate::WriteBatch::default()
        })
        .unwrap();
        assert_eq!(s.cohort_sums(day, day + 2, 1).unwrap().len(), 2);
        assert!(s.cohort_sums(day, day + 2, 24).is_err());
    }

    /// Every read the overview makes is an indexed seek, never a scan of
    /// a table (§10.9: ≤ 50 ms whatever the index size).
    #[test]
    fn overview_reads_use_indexes() {
        // A year of hourly rows, so the planner sees a table of that size.
        let mut s = store();
        let mut counters = Vec::new();
        let mut cohorts_rows = Vec::new();
        let src = SourceId::from_sql(0).unwrap();
        for h in H - 365 * 24..H {
            for metric in [1, 4, 10, 11, 12] {
                for key in 0..4 {
                    counters.push(Counter {
                        hour: h,
                        metric,
                        dim: 0,
                        key,
                        value: 1,
                    });
                }
            }
            for (stage, reason) in [(1, 0), (4, 0), (5, 0), (6, 1), (6, 9)] {
                cohorts_rows.push(CohortCount {
                    cohort: h,
                    source: src,
                    stage,
                    reason,
                    count: 1,
                });
            }
        }
        s.add_counters(&counters).unwrap();
        s.write(&crate::WriteBatch {
            cohorts: &cohorts_rows,
            events: &(0..2000)
                .map(|i| Event {
                    at: H * 3600 - i * 4000,
                    kind: 3 + (i % 3) as u32,
                    detail: String::new(),
                })
                .collect::<Vec<_>>(),
            ..crate::WriteBatch::default()
        })
        .unwrap();
        let plan = |sql: &str, params: &[i64]| -> String {
            let mut stmt = s
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params), |r| {
                    r.get::<_, String>(3)
                })
                .unwrap();
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join("\n")
        };
        // One hour's rows, as `table_sums` asks for them.
        let slot = |by| {
            let (cols, tail) = grouped(&[by]);
            slot_sql("rollup_hour", "hour", cols, tail)
        };
        let rollup: &str = &slot(RollupBy::HourDim);
        let rollup_all: &str = &slot(RollupBy::All);
        let rollup_total: &str = &slot(RollupBy::Hour);
        let events =
            "SELECT at, kind, detail FROM events WHERE at >= ?1 AND at < ?2 ORDER BY at, id";
        let before = "SELECT at, kind, detail FROM events WHERE at < ? AND kind IN (?, ?)
             ORDER BY at DESC, id DESC LIMIT 1";
        let watermarks =
            "SELECT hour, last_id FROM index_watermark_hour WHERE hour BETWEEN ?1 AND ?2";
        let first =
            "SELECT min(coalesce((SELECT min(hour) FROM rollup_hour WHERE hour > 0), 1 << 62),
                        coalesce((SELECT min(cohort) FROM cohort_hour WHERE cohort > 0), 1 << 62))";
        for (sql, params, want) in [
            (
                rollup,
                &[1, 2][..],
                "SEARCH rollup_hour USING PRIMARY KEY (hour=? AND metric=?)",
            ),
            (
                rollup_all,
                &[1, 2][..],
                "SEARCH rollup_hour USING PRIMARY KEY (hour=? AND metric=?)",
            ),
            (
                rollup_total,
                &[1, 2][..],
                "SEARCH rollup_hour USING PRIMARY KEY (hour=? AND metric=?)",
            ),
            (
                COHORT_ROWS,
                &[1, 2][..],
                "SEARCH cohort_hour USING PRIMARY KEY (cohort>? AND cohort<?)",
            ),
            (
                events,
                &[1, 2][..],
                "SEARCH events USING INDEX events_at (at>? AND at<?)",
            ),
            (
                before,
                &[1, 3, 4][..],
                "SEARCH events USING INDEX events_at (at<?)",
            ),
            (
                watermarks,
                &[1, 2][..],
                "SEARCH index_watermark_hour USING INTEGER PRIMARY KEY (rowid>? AND rowid<?)",
            ),
            (
                first,
                &[][..],
                "SEARCH rollup_hour USING PRIMARY KEY (hour>?)",
            ),
        ] {
            let p = plan(sql, params);
            assert!(p.contains(want), "{sql}\n{p}");
            // Rows in the key's order are never sorted again.
            assert!(!p.contains("TEMP B-TREE"), "{sql}\n{p}");
            for table in [
                "rollup_hour",
                "cohort_hour",
                "events",
                "torrents",
                "index_watermark_hour",
            ] {
                assert!(!p.contains(&format!("SCAN {table}")), "{sql}\n{p}");
            }
        }
        // The SQL written out above is the store's own.
        let src = include_str!("insights.rs");
        assert!(src.contains("ORDER BY at DESC, id DESC LIMIT 1"));
    }
}
