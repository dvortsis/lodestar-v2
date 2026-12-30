# Metric contracts

What every number in the UI means, how it's formatted, and which JSON field
carries it. Architecture §10.12 (data display contracts) and §10.9 (Insights)
are the source of truth; this file makes them precise enough for the
formatters (W8, `web/src/lib/format/`), the API DTOs (B1) and the
analytics-validation matrix (§10.17). If this file and the architecture
document disagree, the architecture document wins and this file is fixed.

**Rules that apply everywhere:**
- **One formatter per metric** (§10.12). Facets, rows, the drawer, tooltips,
  tables, chart axes, KPIs, CSV labels and the digest all call the same
  function. No component formats a number itself.
- **The client never computes counts, cohorts or percentages** (build plan P1; now `runner/standards.md` §4).
  Every rate, share, conversion and percentile in this file is computed by the
  server and arrives in the response. Formatters only present.
- **Every displayed count, KPI and chart container carries a `data-testid`**
  (§10.12 validation hooks).
- **Series names on `/metrics`.** Every series carries the `lodestar_` prefix, and labels follow in braces as usual. The tables in this file give the bare name, so `dht_sample_sent_total` is scraped as `lodestar_dht_sample_sent_total` and `dht_queries_sent_total{purpose}` as `lodestar_dht_queries_sent_total{purpose="ping"}`. Where prose or a query quotes a `lodestar_` series name (§7.6, the crawler gate), it is the scraped name.
- **Locale** is the UI locale (`en`, `zh`); every `Intl` call takes it.
  **Timezone** is the user's setting (default: the browser's), passed as
  `timeZone` to every `Intl.DateTimeFormat`; Insights shows which one is in use.

---

## 1. Value states: null, zero, estimated, sampled

| State | Meaning | Display | Formatter input |
|---|---|---|---|
| **Null** | Unknown: never measured (never scraped, not classified yet, no data for the period) | `—` (U+2014 em dash), with an accessible name from the metric ("Never scraped", "Not measured") | `null` |
| **Zero** | Measured and really 0 | `0` (formatted like any other value) | `0` |
| **Estimated** | The value itself is an estimate (DHT estimate, harvest uniqueness, histogram percentiles, `≈` totals) | `≈` + U+00A0 + value, e.g. `≈ 2.4M` | `{ value, approx: true }` |
| **Sampled** | Computed on a uniform sample (facets above 1M matches, or above 300k when the index has a segment of more than 300k torrents) | `≈` + value, plus a note once per panel: "Counts are estimated from a sample" (glossary) | `{ value, approx: true }`; the panel reads `sampled` from the response |
| **Gap** | A time bucket with no data (crawler paused, history ring gap) | A **gap** in lines; an empty bin in bars; `—` in tables. **Never drawn as 0.** | `null` in the series |
| **Incomplete** | A discovery cohort that isn't final (§10.9.3) | Hatched mark + the word "incomplete"; excluded from the yield KPI | `final: false` on the cohort |

- `≈` is never added by the client on its own judgement: it appears only when
  the field's `*_approx` / `sampled` / `approx` flag is set, or for metrics this
  file marks **always ≈**.
- A null is never coerced to 0 for sorting or summing in the client. The
  server sorts (never-scraped torrents sort last under `seeders` descending,
  §8).

## 2. Time bases

Every chart subtitle names its time base (§10.9.3).

| Base | Definition | Used by |
|---|---|---|
| **Event time** | The UTC hour (or day) the event happened: a torrent stored, indexed, a search answered | Trend, "new searchable", ingest rate, Serve, stage-detail counters |
| **Discovery cohort** | The UTC hour a hash was **first harvested**. Later stages count progress *of that cohort* | Funnel, loss reasons, end-to-end yield, time to searchable |
| **Snapshot** | The value now (at the last rollup flush or index commit) | Searchable torrents, queue depths, sizes, health |
| **Per-torrent timestamp** | One torrent's own times (`discovered_at`, `last_seen_at`, `last_scrape_at`, `metadata_at`) | Rows, drawer, facets |

Hours and days are UTC buckets on the server. Day buckets for display are
**UTC days** (rollups are compacted to UTC days); the axis labels say "UTC"
when the user's timezone isn't UTC. All API timestamps are **Unix seconds
(integer, UTC)**.

## 3. Formatters

All live in `web/src/lib/format/`. Each is a pure function
`(value, locale, opts?) => string`, plus a `…Parts` variant where a component
needs the unit separately (axis labels). A number and a unit symbol the
formatter adds itself (bytes, `/h`) are joined with U+00A0 (no-break space);
units from `Intl` keep the `Intl` spacing.

**Every example below is the exact output of the stated options in Node 22
(ICU as shipped) for `en` and `zh`.** W8's unit tests are written from these
rows; if an `Intl` upgrade changes an output, the test and this table change
together. `timeZone` in the examples is `UTC`; the date is
2026-10-22 14:05 UTC (a Thursday).

| Formatter | Options | en | zh |
|---|---|---|---|
| `formatCount` | `Intl.NumberFormat(locale, { maximumFractionDigits: 0 })`. Exact integers with grouping. | `0`, `1,284`, `84,210` | `0`, `1,284`, `84,210` |
| `formatCompact` | `Intl.NumberFormat(locale, { notation: 'compact', maximumFractionDigits: 1, useGrouping: Math.abs(n) < 10_000 })`. Only where this file says so (KPIs, the Insights status row, status pill, headline stats, axis ticks); tables and tooltips use `formatCount`. zh compacts only from 万 (10⁴), and groups what's below it. | `950`, `1.2K`, `84.2K`, `2.4M`, `12.4M` | `950`, `1,200`, `8.4万`, `240万`, `1240万` |
| `formatBytes` | **IEC, base 1024**: B, KiB, MiB, GiB, TiB, PiB. Unit = the largest whose value is ≥ 1. Digits `d` = 0 for B; otherwise 2 if the value is < 10, 1 if < 100, else 0. Number via `Intl.NumberFormat(locale, { minimumFractionDigits: d, maximumFractionDigits: d })` (fixed digits, so tabular columns align), then U+00A0 and the unit symbol. If rounding reaches 1024, step up a unit. Unit symbols are the same in every locale. Never SI (`kB`, `GB`). | `512 B`, `4.37 GiB`, `38.2 MiB`, `912 KiB`, `1.00 MiB` (never `1024 KiB`) | same as en |
| `formatPercent` | Input is a **ratio 0–1** from the server. `Intl.NumberFormat(locale, { style: 'percent', minimumFractionDigits: f, maximumFractionDigits: f })`, `f = 1` for rates (conversion, yield, zero-result rate, reply ratio, coverage), `f = 0` for distribution shares (category mix, loss-reason share). Edges: a non-zero value that would round to 0 shows `<` + the smallest step (`<0.1%`, `<1%`); a value < 1 that would round to 100% shows `>99.9%` / `>99%`. | `37.4%`, `82%`, `0.0%`, `<0.1%`, `>99.9%` | same as en |
| `formatShare` | Composition only. Input is the server's **whole percent** (integer 0–100; any non-zero share is ≥ 1 and only a complete one is 100, `classify::Composition::pct_bytes`). `Intl.NumberFormat(locale, { style: 'percent', maximumFractionDigits: 0 }).format(pct / 100)`; the division is a unit change, not a computation. The dominant-share label is the message `dominant_share` ("{share} {group}"). | `82%`, `1%`, `100%`; label `82% video` | `82%`; label TBD |
| `formatRate` | `formatCompact(value)` inside the message `rate_per_hour` = `{n}/h` (en; zh TBD). Per-day uses `rate_per_day` = `{n}/d`. | `1.2K/h`, `0/h` | TBD |
| `formatDelta` | The metric's own number options plus `signDisplay: 'exceptZero'`, then every U+002D hyphen-minus in the result is replaced with U+2212 (minus). A value that rounds to zero prints unsigned. Always paired with an up/down icon and the period text ("vs previous 7 days"); never colour alone. | `+1,240`, `−3`, `0`; the change of a ratio is in points, f = 1, without "%", and the text beside it says "points": `−3.2`, `0.0` | same as en, with "百分点" beside points |
| `formatLatency` | Input milliseconds. Below 1,000 ms: `Intl.NumberFormat(locale, { style: 'unit', unit: 'millisecond', unitDisplay: 'short', maximumFractionDigits: v < 1 ? 1 : 0 })`. From 1,000 ms: unit `second`, `maximumFractionDigits: 1`. Percentiles from histograms are **always ≈**. | `0.8 ms`, `12 ms`, `1.4 sec` | `0.8毫秒`, `12毫秒`, `1.4秒` |
| `formatSpan` | Durations (time to searchable, queue age, index lag, days until full). Input seconds. Unit: `second` below 60 s, `minute` below 3,600 s, `hour` below 172,800 s (48 h), else `day`. `Intl.NumberFormat(locale, { style: 'unit', unit, unitDisplay: 'short', maximumFractionDigits: v < 10 ? 1 : 0 })` where `v` is the value in that unit. | `45 sec`, `12 min`, `5.2 hr`, `3.1 days` | `45秒`, `12分钟`, `5.2小时`, `3.1天` |
| `formatRelative` | Rows only. `Intl.RelativeTimeFormat(locale, { numeric: 'auto', style: 'long' })`; unit = the largest of second/minute/hour/day/week/month/year with \|Δ\| ≥ 1, value truncated toward zero. \|Δ\| < 45 s → message `just_now`. Re-rendered at most once a minute. Always paired with `formatDateTime` in a tooltip (the RelativeTime primitive, §10.11). | `3 hours ago`, `yesterday`, `in 5 minutes` | `3小时前`, `昨天`, `5分钟后` |
| `formatDateTime` | Drawer, tables, tooltips. `Intl.DateTimeFormat(locale, { dateStyle: 'medium', timeStyle: 'short', hourCycle: 'h23', timeZone })`. | `Oct 22, 2026, 14:05` | `2026年10月22日 14:05` |
| `formatDateFull` | Chart tooltip headers (§10.9.6). `Intl.DateTimeFormat(locale, { weekday: 'short', year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit', hourCycle: 'h23', timeZoneName: 'short', timeZone })`. Day and week buckets drop `hour`, `minute` and `timeZoneName`. | `Thu, Oct 22, 2026, 14:05 UTC`; day: `Thu, Oct 22, 2026` | `2026年10月22日周四 UTC 14:05`; day: `2026年10月22日周四` |
| `formatDate` | Axis ticks for day buckets, date-only facts. `Intl.DateTimeFormat(locale, { dateStyle: 'medium', timeZone })`. | `Oct 22, 2026` | `2026年10月22日` |
| `formatScore` | 0–100 integer scores (junk). Same options as `formatCount`. | `42` | `42` |

The architecture's example strings ("1.2k/h", "Seen 3 h ago") are
illustrative; the outputs above are the contract.

---

## 4. Torrent metrics (rows, drawer, compare, facets)

| Metric | Definition | Formatter | Null / zero / ≈ | Time base |
|---|---|---|---|---|
| **Size** | Total payload bytes (`torrents.size`), padding files included as stored | `formatBytes` | Never null. 0 is shown as `0 B` (padding-only torrents are junk-flagged) | — |
| **Files** | Number of files in the info dict (`file_count`) | `formatCount` | Never null | — |
| **Seeders** | **Max across sources within the freshness window** (§10.12): the highest seeders count among the sources that answered within the window. The window is the **last answered round**: one scrape round asks every tracker at once. The BEP 33 DHT estimate is **not** a source in the max. It stands in only when no tracker reports (s + l + c > 0), and then `seeders_approx` is true. | `formatCount` | **Null = never scraped → `—`** (and "Never scraped" in the drawer). 0 = scraped, nobody seeding → `0`. ≈ only if the server sets `seeders_approx` (the value came from the DHT estimate alone). | Per-torrent (`last_scrape_at`) |
| **Leechers** | As seeders, for leechers | `formatCount` | As seeders | Per-torrent |
| **Completed** | Max `completed` (downloaded) across reporting trackers; a coarse age hint (§6) | `formatCount` | Null = never scraped | Per-torrent |
| **Trackers reporting** | n of m: n = trackers whose answer had **s + l + c > 0** (opentracker rule, §15), less a suspect outlier; **m = trackers that answered in the last answered round** (`SwarmUpdate.trackers_checked`). Trackers that didn't answer are in neither number. | `formatCount` for each; row `4 / 20`; drawer "Reported by 4 of 20 trackers checked" | Null = never scraped → `—`. `0 / 20` is a real zero. A round where nothing answered (no tracker, no DHT) changes nothing, so n and m keep the last answered round's values. A round only the DHT answered gives `0 / 0` with approximate counts. | Per-torrent |
| **DHT estimate** | BEP 33 bloom-filter estimate of seeds and peers from up to 8 closest responders | `formatCount` | **Always ≈** ("≈ 1,225 seeds"; labelled "estimate"). Null = no estimate (no DHT answer, or no responder stores the hash: "unknown", not "dead") | Per-torrent |
| **Scrape age** | `now − last_scrape_at` (time of the last *answered* round) | `formatRelative` (row focus/hover), `formatDateTime` (drawer) | Null = never scraped | Per-torrent |
| **Swarm trend** | Least-squares slope of the last 7 daily seeders samples, seeders/day; needs ≥ 3 samples | `formatDelta` + "/day" (message) | Null = fewer than 3 samples → "Not enough history" | Per-torrent (daily ring) |
| **Swarm history** | 14 daily + 26 weekly (seeders, leechers) samples, newest first | Axis: `formatCount`, `formatDate`; tooltip `formatDateFull` | Gap samples are `null` → line gaps | Per-torrent, UTC day/week |
| **Suspect swarm** | One tracker reports a swarm the DHT and other trackers don't see (fake-seeding signature, §8) | Label "Suspect seeders" + icon | Boolean | Per-torrent |
| **Discovered** | `discovered_at`: when *we* first saw the key (§6) | `formatRelative` in rows, `formatDateTime` in the drawer | Never null. If the `backfill` flag is set, add the marker "First seen during backfill" | Per-torrent |
| **Last seen** | `last_seen_at`: latest DHT sighting; SQLite is at most 1 h behind the hot column; the API serves the later of the two | `formatRelative` / `formatDateTime` | Never null for stored torrents | Per-torrent |
| **Metadata fetched** | `metadata_at` | `formatDateTime` | Never null | Per-torrent |
| **Piece size** | `piece_len` bytes | `formatBytes` | Never null | — |
| **Junk score** | 0–100, sum of reason weights, capped (§6, M3) | `formatScore` + reasons as text | Null = not classified yet → `—` | — |
| **Composition share** | Share of the torrent's **non-padding** bytes (and, separately, non-padding files) per category group (§10.18 slots), computed server-side as a whole percent: any non-zero share is ≥ 1, only a complete one is 100 (`classify/src/composition.rs`). Padding files are in no group's share. | `formatShare`; dominant share as "82% video" | A group with no files is omitted. A padding-only torrent has an empty composition. | — |
| **Parser confidence** | 0–1 from the release parser / resolver | `formatPercent` (f = 1) | Null = not parsed | — |

## 5. Search metrics

| Metric | Definition | Formatter | Null / zero / ≈ | Time base |
|---|---|---|---|---|
| **Result count** | Matches for the AST | `formatCount` ("1,284 results"); `formatCompact` when approximate ("≈ 2.4M results") | ≈ when `total_approx`. 0 → zero-result state | Snapshot (last commit) |
| **Facet count** | Disjunctive: each facet ignores its own selection (§10.4) | `formatCount`; ≈ + note when sampled | Sampled above 1M matches | Snapshot |
| **Hidden count** | Junk hidden ("N hidden · Show") and filter-hidden ("N hidden by filters · Show") | `formatCount` | 0 → the control isn't shown | Snapshot |
| **Per-clause recovery count** | Results if a clause were removed ("Removing `trackers:>=3` gives 1,240") | `formatCount` | Exact up to 10,000 matches, may be ≈ above ([X-search-one-pass](decisions/2026-12-28-X-search-one-pass.md)) | Snapshot |
| **Took** | Server time for the request | `formatLatency` | — | — |
| **Headline stats** | Total searchable torrents, + new in the last hour (empty state) | `formatCompact`, `formatCount` | — | Snapshot / event time |

## 5a. Histograms (§10.12)

- **Bins are explicit and come from the server** (`{lo, hi, count}`); the client never re-bins. Bins are half-open `[lo, hi)`; the last bin is closed.
- **Size** uses **log bins** with labelled edges. Edges are powers of 2 in bytes, labelled with `formatBytes` (`1.00 GiB`, `4.00 GiB`); the bin label is "lo – hi" with an en dash.
- **Discovered** uses time bins (hour, day or week by range), labelled with `formatDate` / `formatDateFull`; the backfill window is marked.
- **Year** uses one bin per year.
- **Zero baselines**; **empty bins are shown as empty** (present with `count: 0`), never dropped or interpolated.
- Sampled histograms (above 1M matches) carry the panel's `≈` note.
- The exact bin edges for size and the time-bin rule are fixed in B6 and recorded here then.

## 6. Insights metrics (§10.9)

### 6.1 Status row: the stage numbers (§10.9.1)

| Stage | Headline number | Formatter | ≈ | Time base |
|---|---|---|---|---|
| Discover | Unique hashes harvested in range | `formatCompact` | **Always ≈** ("unique (≈)": the seen filter rotates) | Event time |
| Fetch | Metadata retrieved in range | `formatCompact` | Exact | Event time |
| Understand | Stored and classified in range | `formatCompact` | Exact | Event time |
| Index | Searchable torrents | `formatCompact` | Exact | Snapshot |
| Serve | Searches answered in range | `formatCompact` | Exact | Event time |

The text-equivalent ordered list uses `formatCount`.

Fetch and Understand differ from the funnel's Metadata fetched and Stored bars
because the tiles count what happened in the range (event time), and the funnel
follows the hashes first harvested in it (discovery cohort). Discover equals the
funnel's Harvested, Index the total that Movement splits into crawled and
imported, and Serve the Serve section's searches.

### 6.2 Status row: the figures beside them (§10.9.1)

Yield is in the Discover tile, time to searchable in Fetch, new searchable and
the change of the total in Index. The crawled and imported totals open Movement,
and Health is beside Pause.

| KPI | Definition | Formatter | Null / ≈ | Time base |
|---|---|---|---|---|
| **Searchable torrents** | Tantivy document count at the last commit (reconciled, §10.17); Δ vs the previous period's end | `formatCompact` (KPI), `formatCount` (tooltip/table); Δ `formatDelta` | Exact. Imported torrents included and split out: "Imported" (`kpi.imported`) and "Crawled" (`kpi.searchable_crawled`) totals (IMP-5) | Snapshot |
| **New searchable in range** | Crawled torrents that first became searchable in the range (first `index_watermark_hour` covering each id). Imports are a separate count (`kpi.new_searchable_imported`), never added in (IMP-5) | `formatCompact` / `formatCount` | Exact; 0 is real | Event time |
| **End-to-end yield** | Searchable ÷ harvested over **final** cohorts in range | `formatPercent` (f = 1) | Null when no cohort in range is final → `—` + "No completed cohorts yet". Excludes imports | Discovery cohort |
| **Time to searchable** | First harvest → searchable, p50 and p95, over final cohorts | `formatSpan` | **Always ≈** (log-bucket histograms, ≤ 10% resolution). Null as yield | Discovery cohort |
| **Health** | Running / Paused / Degraded + reason | Text + icon (glossary) | — | Snapshot |

### 6.3 Movement (level 2)

| Metric | Definition | Formatter | Notes | Time base |
|---|---|---|---|---|
| **Newly searchable** | Crawled torrents that became searchable per hour (ranges ≤ 7 d) or per UTC day; imports are a separate series (`trend[].searchable_imported`), drawn apart or not at all, never stacked into the crawl's line (IMP-5) | `formatCount`; axis `formatCompact` | Gaps where no rollup exists (paused) | Event time |
| **Unique hashes harvested** | Separate aligned line; no dual axis | `formatCount`; axis `formatCompact` | Always ≈ | Event time |
| **Ingest rate** | **New stored torrents per hour**, not harvested hashes (§10.12); status pill "Crawling · 1.2K/h" | `formatRate` | Over the last full hour | Event time |
| **Annotations** | restart, upgrade, intensity/config change, import (started, finished with new and already-known counts, removed with the count deleted), reindex, network change, paused | Text label + `formatDateFull`; import counts `formatCount` | — | Event time |

### 6.4 Funnel and loss reasons (level 3)

| Metric | Definition | Formatter | Notes | Time base |
|---|---|---|---|---|
| **Stage count** | Hashes of the cohorts in range that reached each stage: Harvested → Peer found → Metadata fetched → Stored → Searchable | `formatCount` | Never increases from one stage to the next (reconciled). Harvested is exact *per cohort* (cohorts count first harvests) | Discovery cohort |
| **Stage conversion** | count(stage n) ÷ count(stage n−1), server-computed | `formatPercent` (f = 1) | Null if the previous stage is 0 | Discovery cohort |
| **Loss reason share** | Share of a stage's losses per reason; 100% stacked bar | `formatPercent` (f = 0), counts `formatCount` | API names, derived from the `Loss` enum in `crates/sources/src/funnel.rs` (which stores numeric codes 1–10 only; the names match the Prometheus labels in `crates/lodestar/src/metrics.rs`): `no_peers`, `timed_out`, `refused`, `encryption_failed`, `oversize`, `invalid`, `blocked`, `evicted`, `gave_up`, `unreachable` (code 10, §16 M2) | Discovery cohort |
| **In progress** | Harvested − Σ terminal outcomes, per cohort | `formatCount` | Shown only on incomplete cohorts | Discovery cohort |

Category filters apply only from Understand onward; with the content filter
active, earlier stages are greyed with the reason (§10.9.3).

### 6.5 Segments (level 4)

All sorted horizontal bars; values `formatCount`, shares `formatPercent`
(f = 0), yields `formatPercent` (f = 1).

| Segment | Metric | Time base |
|---|---|---|
| Category group / content type | Newly searchable by group / type | Event time |
| Harvest strategy (BEP 51 / passive / active lookup) | Yield (searchable ÷ harvested, final cohorts) | Discovery cohort |
| IP family (v4 / v6) | Yield | Discovery cohort |
| Ambiguous names resolved, by method (files / folder / structure / plugin) | Count | Event time |

### 6.6 Exceptions (level 5)

Each item is text + icon + a fix action; numbers inside use the formatter of
the metric they quote (e.g. "Index lag 42 s" → `formatSpan`; "Disk full in
11 days" → `formatSpan`; yield vs baseline → `formatPercent` f = 1).

### 6.7 Serve (level 6)

| Metric | Definition | Formatter | ≈ | Time base |
|---|---|---|---|---|
| Searches per hour | Search requests answered, failed ones included (metric 8) | `formatRate` | Exact | Event time |
| Zero-result rate | Searches with total = 0 ÷ searches that answered with a total (a failed search has none) | `formatPercent` (f = 1) | Exact; null when none answered | Event time |
| Search latency p50, p95 | Server-measured, from metric 9's log buckets (bucket `b` is `[2^(b-1), 2^b)` ms): the rank is ⌈p % of n⌉ and its value the geometric midpoint of the bucket holding it, 0.5 ms for bucket 0 (under 1 ms) and 32,768 ms for the open last bucket, rounded to 0.1 ms ([X-crfix-api-insights](decisions/2026-12-06-X-crfix-api-insights.md)) | `formatLatency` | Always ≈. Null with no searches; p95 also null under 20 searches, where its rank is the slowest search alone | Event time |
| Alerts fired | Saved-search alerts that fired | `formatCount` | Exact | Event time |
| Sends to download clients | Successful sends | `formatCount` | Exact | Event time |
| Notifications delivered (`notifications_delivered`) | Notifications a channel accepted, counted once per notification, after any retries | `formatCount` | Exact | Event time |
| Notifications failed (`notification_failures`) | Notifications that failed, after any retries | `formatCount` | Exact | Event time |

### 6.8 Stage detail pages (§10.9.5)

| Metric | Formatter | Notes |
|---|---|---|
| DHT nodes, routing-table size | `formatCount` | Snapshot |
| Reply ratio (NAT-saturation signal): the share of resolved queries answered, queries answered (a response or error matched to a query awaiting it) over those plus timeouts; queries still in flight and stray replies (late, duplicate, unknown or spoofed) don't count; unknown (—) until one resolves | `formatPercent` (f = 1) | Event time |
| BEP 51 sample yield | `formatPercent` (f = 1) | Event time |
| Keyspace coverage | `formatPercent` (f = 1) | Snapshot |
| Seen-filter load factor | `formatPercent` (f = 1) | Snapshot |
| Queue depth / queue age | `formatCount` / `formatSpan` | Snapshot |
| Fetch outcome breakdown, TCP vs uTP, MSE vs plaintext | `formatCount`, `formatPercent` (f = 1) | Event time |
| Fetch latency histogram | `formatLatency`; bins labelled with edges | Always ≈ percentiles |
| Per-IP limiter rejections, ephemeral-port pressure | `formatCount`, `formatPercent` | Event time |
| Parser confidence distribution, junk score distribution | `formatPercent` / `formatScore` bins | Snapshot |
| Blocklist drops | `formatCount` (counts only) | Event time |
| DB / index / file-index size vs §3 budget, projection | `formatBytes`; projection `formatSpan` ("days until full") | Snapshot |
| NRT commit lag | `formatSpan` (or `formatLatency` < 1 s) | Snapshot |
| Segment count, merges | `formatCount` | Snapshot |
| Scrape coverage (share of torrents with a swarm row) | `formatPercent` (f = 1) | Snapshot |
| Scrape freshness (age of scrape data, p50) | `formatSpan` | Snapshot |
| Per-tracker table: state (ok / backoff / down / banned), reporting hashes, requests by outcome | Text + icon; `formatCount` | Snapshot / event time |
| Cancel rate, facet sampling rate | `formatPercent` (f = 1) | Event time |

---

## 7. UI field contract

JSON field names the API exposes, for B1's DTOs. Types are JSON types;
**nullable** means the field is always present and may be `null` (never
omitted). Times are Unix seconds. Status: **main** = served on `main` today;
**M4** = served since M4's second PR (slices 4–6; the store landed with
#32); **planned** = named here and in the build plan
(§1 "M4 contract"), no code yet.

### 7.1 Torrent summary (search hits and detail)

| Field | Type | Nullable | Metric | Status |
|---|---|---|---|---|
| `id` | integer | no | — | main |
| `hash` | string (40 hex) | no | — | main |
| `hash_v2` | string (64 hex) | yes | — | main |
| `name` | string | no | Raw name (decoded) | main |
| `title` | string | yes | Resolved title; null = not resolved | main on search hits (B5a); planned on detail |
| `resolved_via` | string | yes: null = the name was informative (no resolution) | "resolved via …": `files`, `folder`, `structure` (`classify::ResolvedVia::as_str`); `plugin` arrives with §18 | main on search hits (B5a); planned on detail |
| `resolution` | string | yes: null = none in the name, or not classified | Resolution: the release parser's value, exactly as `res:` takes it (`480p`, `576p`, `720p`, `1080i`, `1080p`, `1440p`, `2160p`, `4320p`; aliases such as `4k`, `8k` or a bare `1080` arrive in this form) | main on search hits (X-hit-resolution); not on detail |
| `size` | integer (bytes) | no | Size | main |
| `files` | integer | no | Files | main |
| `piece_len` | integer (bytes) | no | Piece size | main |
| `discovered_at` | integer | no | Discovered | main |
| `metadata_at` | integer | no | Metadata fetched | main |
| `last_seen_at` | integer | no | Last seen | M4 |
| `flags` | string[] | no | `private`, `v2`, `hybrid`, `padding`, `symlinks`, `imported`, `backfill`, `files_partial`, `single_file`, `warnings` | main |
| `content_type` | string | yes | `movie`, `tv`, `music`, `audiobook`, `ebook`, `comic`, `software`, `game`, `images`, `video`, `other`, `adult`; null = not classified | main on search hits (B5a); planned on detail |
| `adult_kind` | string | yes | `scene`, `movie`, `photos`, `comics`, `game`, `vr`, `audio`; non-null only when `content_type = "adult"` | main on search hits (B5a); planned on detail |
| `composition` | `{group, files, bytes, pct_bytes, pct_files}[]` | no (may be empty) | Composition; `group` ∈ `video`, `audio`, `software`, `documents`, `images`, `archives`, `other`; `files`/`bytes` exclude padding; `pct_*` are whole percents (0–100) of non-padding bytes/files, rounded as `Composition::pct_bytes`; groups in the bar's order (§10.18), groups with no files left out | main on search hits (B5a); planned on detail |
| `junk_score` | integer 0–100 | yes: null = not classified | Junk score | main on search hits (B5a); planned on detail |
| `junk_reasons` | string[] | no | Stable reason keys (§6 M3) | main on search hits (B5a); planned on detail |
| `hidden_by_filter` | boolean | no | Hidden by a §20 filter rule | planned |
| `why` | string[] | no | Filter reason keys; empty unless hidden | planned |
| `seeders` | integer | **yes: null = never scraped** | Seeders | M4 |
| `leechers` | integer | yes (as seeders) | Leechers | M4 |
| `completed` | integer | yes (as seeders) | Completed | M4 |
| `seeders_approx` | boolean | no | True when no tracker reported and the DHT estimate supplied the counts (signed off in M4: the DHT stands in, it's never part of the max) | M4 |
| `trackers_reporting` | integer | yes (as seeders) | Trackers reporting (n); a suspect outlier isn't counted, and with only it and the DHT the DHT stands in (`seeders_approx`) | M4 |
| `trackers_checked` | integer | yes (as seeders) | Trackers checked (m): trackers that answered in the last answered round | M4 |
| `last_scrape_at` | integer | yes (as seeders) | Scrape age | M4 |
| `swarm_suspect` | boolean | no | Suspect swarm (`swarm_flags::SUSPECT`) | M4 |
| `score` | number | no | Relevance (hits only) | main |
| `matched_files` | integer[] | omitted unless the query has a file clause | Matched-file positions | main |
| `matched_file_count` | integer | omitted exactly when `matched_files` is | Matched files, exact over the torrent's indexed files (smart mode leaves some files of large packs out, architecture §8): how many match, however many `matched_files` lists | main |

"Never scraped" means: no `swarm` row, or a row with `trackers_checked = 0`
and no DHT estimate. The six nullable swarm fields (`seeders`,
`leechers`, `completed`, `trackers_reporting`, `trackers_checked`,
`last_scrape_at`) are then all `null` together.

### 7.2 Detail-only (swarm section)

| Field | Type | Nullable | Metric | Status |
|---|---|---|---|---|
| `dht_seeds` | integer | yes: null = no estimate | DHT estimate (always ≈) | M4 |
| `dht_peers` | integer | yes (as `dht_seeds`) | DHT estimate | M4 |
| `swarm_trend` | number (seeders/day) | yes: null = < 3 daily samples | Swarm trend | M4 |
| `swarm_trackers` | `{url, seeders, leechers, completed, at}[]`; `url` never null | no (may be empty) | Per-tracker table; reporting trackers only, as of the last answered round. `at` is when that tracker answered | M4 |
| `swarm_history` | `{daily: Sample[14], weekly: Sample[26]}` | yes: null = no ring kept | Swarm history; newest first | M4 |
| `Sample` | `{at: integer, seeders: integer\|null, leechers: integer\|null}` | — | `at` = start of the UTC day or week; null counts = gap (`0xFFFF`). Days are Unix epoch days (UTC); a week is epoch-day / 7, so **weeks start on Thursday 00:00 UTC**. Counts saturate at **65,534**: show 65,534 as `≥ 65,534` | M4 |
| `file_list`, `file_list_total`, `magnet` | as today | no | — | main |

### 7.3 Search response

| Field | Type | Nullable | Metric | Status |
|---|---|---|---|---|
| `total` | integer | no | Result count | main |
| `total_approx` | boolean | no | ≈ on the result count. A search counts every match, however many ([X-search-one-pass](decisions/2026-12-28-X-search-one-pass.md)), so it's set only when the page left out rows the index still had and more matches lie past it. `exact=1` asks for the exact `groups` count of a grouped search | main (B5a) |
| `took_ms` | number | no | Took | main |
| `hidden_junk` | integer | no | Hidden count (junk) | planned (needs the default junk threshold, §16 "B5a") |
| `hidden_count` | integer | no | Hidden count (filters); distinct from the per-torrent `hidden_by_filter` | planned |
| `next_cursor` | string | yes: null = last page | — (the next page, from the same snapshot) | main (B5a) |
| `canonical`, `stemmed`, `offset`, `limit`, `hits` | as today | no | — | main |

### 7.4 Facets response (B6)

`GET /facets` (the search's `q`, `sort`, `hidden`, optional `lease` = a
search's `next_cursor`, `limit.<facet>=` 1–100) or `POST` with the AST.
Counts are over exactly what `/search` returns for the same parameters.

| Field | Type | Nullable | Notes |
|---|---|---|---|
| `total`, `total_approx` | integer, boolean | no | The search's result count. With `lease`, the number that search counted, always (before `/search` takes off rows its page left out). Without `lease` it's the same number too, unless `total_approx` is set: above 200,000 matches, where the counts are sampled, it can be an estimate ([X-total-one-rule](decisions/2026-12-29-X-total-one-rule.md)) |
| `sampled` | boolean | no | True when any group was computed on a sample (a pass above 1M matches) |
| `sample_rate` | number 0–1 | yes: null when not sampled | Share of the documents a sampled pass visited, for the "≈" note (`sampled_note`) |
| `facets.<name>` | `{approx: boolean, distinct: integer, other: integer, values: {value: string, count: integer, selected: boolean, excluded: boolean}[]}` | no | Term facets; **disjunctive** (each ignores the query's own clauses on it, architecture §16 "B6"). `values`: the top 8 (or `limit.<name>`) by count, ties by value, then any selected or excluded value outside them (count may be 0). `other`: the unlisted values' counts summed. `approx`: sampled, show "≈". Flags (`private`, `v2`, `ambiguous`, `imported`, `backfill`) list `yes` and `no`. Names: `type`, `ext`, `res`, `category`, `lang`, `group`, `codec`, `audio`, `hdr`, `private`, `v2`, `has`, `ambiguous`, `imported`, `backfill`, and `adult` only when it has values |
| `histograms.<name>` | `{approx: boolean, unit: string, missing: integer, bins: {lo: integer, hi: integer\|null, count: integer, backfill: boolean}[]}` | no | Explicit bins, `lo` inclusive, `hi` exclusive (null: open top bin); empty bins present with `count: 0`. Not disjunctive: bins + `missing` sum to the result count. `size`: bytes, `[0, 1 MiB)`, then powers of two to `[512 GiB, 1 TiB)`, then `[1 TiB, ∞)`. `discovered`: UTC seconds; `unit` is `hour`, `day`, `week` (Unix epoch weeks, from Thursday 00:00 UTC, as §7.2), `month` (UTC calendar months) or `year` (UTC calendar years), chosen from the matches' range (< 48 h, < 90 days, < 104 weeks, < 10 years, else years). When that range is more than four times as wide as its 1st to 99th percentile (stray dates: a source's `created_at` of 0, a year 9999), the bins cover the percentile range widened by half on each side and the matches outside that are counted in one edge bin each, `[earliest, start)` and `[end, null)`, so edge bins can be irregular. At most 130 bins (the earliest years go in the lower edge bin past that). `year`: the release's first year, `[y, y + 1)`; `missing` = no year parsed |
| `backfill_before` | integer (Unix seconds) | yes: null = unknown | The crawler's first run; a `discovered` bin with `backfill: true` ends by then (§10.4 "Backfill" marker). Labels use the user's timezone; edges stay UTC (§2) |
| `buckets.seeders`, `buckets.trackers` | term facet (as `facets.<name>`), values `≥1`, `≥5`, `≥50`, `never_scraped` | yes: **null until M4's swarm fields are indexed** | Never zeros while unavailable: show "—" |
| `unavailable` | string[] | no | Groups this index can't serve: fields an older index lacks during a rebuild ("index rebuilding; … not yet available"), and `seeders`/`trackers` until M4 |
| `canonical`, `took_ms` | as `/search` | no | — |

### 7.5 Insights (B11a)

`GET /insights/overview?range=24h|7d|30d|all|custom&from=&to=&compare=0|1`
(default `7d`) and `GET /insights/events?from=&to=`. All **main** (B11a).
Ranges are normalized to whole UTC hours ending with the current one, or
to whole UTC days beyond 7 days or when the range reaches a compacted day
(B11b, §7.7); `custom` takes Unix seconds and stops at the current hour. A
bad `range`, `from`, `to` or `compare` is a `400` with `field`. Every
number comes from the rollups (`rollup_hour`, `cohort_hour`, their daily
twins `rollup_day` and `cohort_day`, `events`) or a snapshot the process
keeps; none from `torrents` or the index.

| Field | Type | Nullable | Metric | Time base |
|---|---|---|---|---|
| `range` | `{bucket: "hour"\|"day", from: integer, to: integer, tz: "UTC"}` | no | Context bar; `bucket` is the trend's and funnel's: `day` past 7 days, and for any range reaching a compacted day (B11b); with Compare, both periods share it | — |
| `updated_at` | integer | no | "Last updated" | — |
| `stages.discover` | integer | no | Status row: first harvests in range (cohort harvested counts). Always ≈ | Event time (= cohort hour) |
| `stages.fetch` | integer | **yes: null when the range starts before fetches were counted by event time** (`insights_state.funnel_events_since_hour`, the first whole hour after the V11 upgrade): unknown, never 0 | Status row: metadata fetched in range (`metric::FUNNEL_EVENTS`, dim `Fetched`; B11b) | Event time (the writer's flush, within 5 s) |
| `stages.understand` | integer | no | Status row: newly stored (`metric::STORED`) | Event time |
| `stages.index` | integer | yes: null when search is off | Status row (= `kpi.searchable`) | Snapshot |
| `stages.serve` | integer | nullable in the schema; filled since X-crfix-api-insights (0 with no searches) | Status row: `serve.searches` | Event time |
| `kpi.searchable` | integer | yes: null when search is off | Searchable torrents (`/stats`'s `searchable_torrents`) | Snapshot |
| `kpi.searchable_delta` | integer | yes: null without Compare, for `all`, with search off, or with no snapshot from the previous period's end | Δ: `kpi.searchable` less `previous.kpi.searchable` (removals included) | Snapshot |
| `kpi.imported` | integer | yes: null until the recorder's first read at start | Imported total: searchable torrents that were imported (`insights_state.imported`, kept exact by the store since B11b) | Snapshot |
| `kpi.new_searchable` | integer | no | New searchable in range, **crawled only** (imports excluded since IMP-5); 0 is real | Event time |
| `kpi.new_searchable_imported` | integer | no | Imported torrents newly searchable in range (`NEWLY_SEARCHABLE` key 1, IMP-5); 0 is real | Event time |
| `kpi.searchable_crawled` | integer | yes: null when `kpi.searchable` or `kpi.imported` is | `kpi.searchable` less `kpi.imported`, at least 0 (IMP-5) | Snapshot |
| `kpi.yield` | number 0–1 | yes: null = no final cohort | End-to-end yield over final cohort hours; imports excluded | Discovery cohort |
| `kpi.new_searchable_delta` | integer | yes: null without Compare (and for `all`) | Δ: `kpi.new_searchable` less `previous.kpi.new_searchable` (B11b) | Event time |
| `kpi.yield_delta` | number −1–1 | yes: null without Compare or when either yield is null | Δ in ratio points: `kpi.yield` less `previous.kpi.yield` (B11b) | Discovery cohort |
| `kpi.time_to_searchable_p50_delta_s`, `kpi.time_to_searchable_p95_delta_s` | integer (seconds) | yes: as `yield_delta` | Δ of each percentile (B11b). Always ≈ | Discovery cohort |
| `kpi.time_to_searchable_p50_s`, `kpi.time_to_searchable_p95_s` | integer (seconds) | yes (as yield) | Time to searchable over final cohort hours: the midpoint of the log bucket (edges ×1.1, within 5%) holding the rank. Always ≈ | Discovery cohort |
| `kpi.health` | `{state: "running"\|"paused"\|"degraded", reason: "paused"\|"writer_stalled"\|"index_lag"\|null}` | no | Health: paused first, then stale, then index lag > 30 s | Snapshot |
| `trend[]` | `{at: integer, searchable: integer\|null, searchable_imported: integer\|null, harvested: integer\|null}` | no | Movement, one point per bucket from `range.from`. `searchable` is crawled only and `searchable_imported` the imports (IMP-5). A count is **null where nothing was measured** (no coverage row: the crawler paused, or the server not running) and 0 where it was measured and was 0 | Event time |
| `annotations[]` | `{at: integer, kind: string, text: string, import: {job: integer, source: string, new: integer\|null, merged: integer\|null, removed: integer\|null}\|null}` | no | At most the oldest 1,000 (`/insights/events` sets `truncated` when there were more). `kind` ∈ `restart`, `stopped`, `paused`, `resumed`, `intensity`, `import_started`, `import_finished`, `import_removed`; other event codes are skipped. `text` is the event's detail (the version, the new intensity, an import's `key=value` words), possibly empty. `import` is null except on the import kinds (IMP-5): `import_started` when a job begins reading its source; `import_finished` when it stops writing (reading done, or cancelled or failed after it began), with `new` (novel records) and `merged` (records the store already had: the overlap, master plan H3); `import_removed` with `removed`, the torrents its removal deleted, summed over the removal's steps | Event time |
| `funnel[]` | `{cohort: integer, final: boolean, stages: {harvested, peer_found, fetched, stored, searchable: integer}, conversion: {peer_found, fetched, stored, searchable: number\|null}, losses: {<reason>: integer}, in_progress: integer}` | no | Funnel by cohort (hours up to 7 days, UTC days beyond; a day is final when all its hours are), cohorts with any count only. `losses` lists every reason (§6.4), 0 where none. `conversion` is each stage ÷ the one before, null when that is 0. `in_progress` = harvested − stored − lost, at least 0 | Discovery cohort |
| `funnel_total` | `{cohorts, final_cohorts, in_progress: integer, stages, conversion, losses, loss_share: {<reason>: number\|null}}` | no | The funnel over the whole range; `loss_share` is each reason's share of all losses, null when nothing was lost | Discovery cohort |
| `serve` | `{searches: integer\|null, zero_result_rate: number\|null, latency_p95_ms: number\|null, alerts_fired: integer\|null, sends: integer\|null}` | no | Serve, as §6.7 defines it: `searches` (failures included, 0 with none), `zero_result_rate` and `latency_p95_ms` from metrics 8 and 9 (X-crfix-api-insights). `alerts_fired` and `sends` stay null until their counters exist (B9's alert counts, the integrations' send counters). Hours before #48's counters existed read as 0 searches where the crawler measured them: there's no "searches since" mark | Event time |
| `ingest_per_hour` | integer | **yes: null when the last full hour wasn't measured and stored nothing** | Ingest rate: newly stored in the last full UTC hour | Event time |
| `stale` | `{since: integer, reason: "paused"\|"writer_stalled"}` | yes: null = fresh | Stale banner: > 120 s since the writer's last flush (`since`; the pipeline's start when there was none). While running, a look that finds nothing to write counts as a flush: the writer looks every 5 s, and notes it when nothing waits to be written again and no store write failed in the last 60 s (X-idle-not-stalled). While paused only a commit counts | — |
| `segments` | object, below | no | Level 4 | — |
| `exceptions[]` | `{kind: string, severity: "warning"\|"error", value: number\|null, unit: string\|null, since: integer, fix: {kind: "settings"\|"stage", target: string}, rows?: string[], core_gate?: {phase: 1\|2, after: integer, max_id: integer, progress?: number, stalled_since?: integer, failed_attempts?: integer}}` | no (may be empty) | Level 5, whatever the range. `kind` ∈ `index_lag` (> 30 s; an error past 600 s; `unit` `s`; fix: stage `index`) and `cohort_stalled` (hashes in progress, the crawler running ≥ 3,000 s in each of the last 2 full hours, and nothing stored in them; `unit` `torrents`; fix: stage `fetch`). `yield_below_baseline` (B11b): end-to-end yield of the newest 24 cohort hours final by age (72–96 h ago) below 75% of the 7 days of cohort hours before them (an error below 50%), when the recent hours harvested ≥ 500 keys and the baseline ≥ 3,500; `value` the recent yield, `unit` `ratio`, `since` the recent hours' start; fix: stage `fetch`. `filter_rows_unreadable` (F-filter-load-fail-closed): stored filter rows the engine couldn't read at its last load; `value` how many distinct rows, `unit` `rows`, `rows` up to 20 of them as the Filters & Safety screens name them (`U-3`, `C-2`; present only for this kind), `since` when the first was found (reset on restart); an error while any of them fails closed, a warning while all are skipped; fix: settings `filters`. `filter_core_gate` ([X-core-gate-progress-ui](decisions/2026-12-19-X-core-gate-progress-ui.md)): a change made the core hold more, and search and browse serve only the torrents judged again since, with the claims other sources made on them ([X-sec-SD-04](decisions/2026-12-23-X-sec-SD-04.md)); `value` and `unit` null, `since` when the gate was set; a warning while the re-judge moves, an error once it's stuck (`stalled_since` set: search and browse keep most of the library out until someone acts, [X-core-gate-stalled-severity](decisions/2026-12-19-X-core-gate-stalled-severity.md)); fix: settings `filters`. `core_gate` (present only for this kind): `phase` 1 while it judges the likeliest torrents first, 2 while it judges every torrent in id order; `after` the id up to which torrents are served; `max_id` the highest stored torrent id; `progress` phase 2 only, `after / max_id` rounded down to whole percent and held at 0 to 0.99, absent in phase 1 and while no torrent is stored; `stalled_since` and `failed_attempts`, once putting aside what wouldn't read in one of its batches, or judging the claims, has failed 3 times in a row, when the first of those failures was and how many have. Still waiting for a counter: `nat_saturation` (a DHT reply-ratio history), `ephemeral_ports` and `port_unreachable` (socket counters), `scrape_bans` (#48's `SCRAPE_REQUESTS`), `parser_confidence` (a confidence rollup), `disk_projection` (a data-size growth rate; free space is measured), `network_path` (a FUSE/network-path probe) | Snapshot |
| `previous` | `{range, stages: {discover, fetch, serve, understand}, kpi: {searchable, new_searchable, new_searchable_imported, yield, time_to_searchable_p50_s, time_to_searchable_p95_s}, trend[], serve, segments}` | **absent** without `compare=1` and for `all` | The period of equal length just before, for Compare. `previous.kpi.searchable` is the last hourly snapshot of the searchable count (`metric::SEARCHABLE`) in the day before the range starts (a compacted day's is its last hour's), null when there's none. `previous.stages.fetch` is null as `stages.fetch`. `previous.segments` is the previous period's `segments`, same shape and Adult rule (B11b) | As the current fields |

**Finality:** a cohort hour is final once it has ended with nothing in
progress (harvested = stored + lost) and everything stored searchable, or
once more than the 72 h retry horizon has passed since it ended.

**`segments`** (rows sorted by value, descending, then key; **Adult left
out entirely while "Show adult content" is off**):

```
segments: {
  by_content_type: {key: string, searchable: integer}[],  // event time, crawled only (IMP-5); key = content type, or "unclassified"
  by_group:        {key: string, searchable: integer}[],  // event time; video (movie, tv, video), audio (music,
                                                          // audiobook), documents (ebook, comic), software
                                                          // (software, game), images, other, adult, unclassified
  by_source:       {key: string, harvested: integer, searchable: integer, yield: number|null}[]
                                                          // discovery cohort, final cohort hours; key = plugin name
}
```

Still waiting: `by_strategy` and `by_ip_family` here (the cohort table
has no strategy or address-family dimension yet; Discover's
`by_strategy` is volume by event time) and `resolved_by` (needs a
resolution counter).

**`GET /insights/events`:** `{annotations: Annotation[], paused: {from:
integer, to: integer|null}[], truncated: boolean}`. `paused` lists the
paused spans overlapping the range (one starting before it begins at its
pause; `to` null while still paused), so the client draws gaps.
`annotations` is the same list as the overview's, the oldest 1,000
(`truncated` when there were more).

### 7.6 Stats, crawler and network check (B14)

`GET /stats` feeds the global bar and the status pill; `GET /crawler` the
bar's Pause/Resume and intensity control; `GET /network/check` the
first-run wizard's step 3 and the dashboard's "reachable" flag;
`GET /sources` Settings → Sources (§18.8). Every count reads the counter
`/metrics` (or the status page) shows; rates are the server's, from
samples of those counters every 10 s. All **main** (B14).

| Field | Type | Nullable | Unit / meaning | Formatter | Time base |
|---|---|---|---|---|---|
| `stats.searchable_torrents` | integer | yes: null = search is off | Documents in the index (`lodestar_search_docs`) | `formatCompact` | Snapshot |
| `stats.stored_torrents` | integer | yes: null while the start-up count runs (seconds after a start on a large store; `pipeline.torrents_counted` when it lands), and for the rest of the run if the store couldn't be counted in the start's snapshot. Never a partial count. The `crawler` event's `torrents` and `/status`' `torrents` are the same value, null alike | Torrents stored (`lodestar_torrents`): the count at start plus what the writer has stored since | `formatCompact` | Snapshot |
| `stats.harvested_per_hour` | number | yes: null in the first minute after start or a resume, and while paused (a gap, not a zero); after a resume the 5 min window starts at the resume | Keys the sources reported (`lodestar_intake_received_total`), per hour over the last 5 min | `formatRate` | Event time |
| `stats.fetched_per_hour` | number | yes (as `harvested_per_hour`) | Info dicts fetched (the pool's `fetched`, as on the status page), per hour over the last 5 min | `formatRate` | Event time |
| `stats.queue_depth` | integer | no | Keys queued or in flight in the fetch pool (`lodestar_fetch_pending`) | `formatCount` | Snapshot |
| `stats.index_lag_s` | integer (s) | yes: null when search is off, or the index is behind and hasn't committed since the start (a backlog after a restart) | 0 when everything stored is searchable (the index watermark ≥ the store's highest torrent id); while behind, seconds since the index last committed (the indexer's `last_commit`), so a stalled index shows a growing lag | `formatSpan` | Snapshot |
| `stats.data_bytes` | integer (bytes) | yes: null when the directory can't be read | Bytes in the data directory (database, index, state), measured at most every 30 s | `formatBytes` | Snapshot |
| `stats.disk_free_bytes` | integer (bytes) | yes: where the volume's free space can't be read (X-aud-disk-free) | Free bytes to Lodestar's user on the data directory's volume, measured at most every 30 s | `formatBytes` | Snapshot |
| `stats.dht_enabled` | boolean | no | The DHT is on in the settings this process started with (also while it is paused, waits for the VPN or has no nodes). Off: the status pill claims no stall because nothing arrives | — | Snapshot |
| `stats.sampling_blocked` | `{reason: string, remaining_s: integer}` | yes: null = the DHT samples, hasn't reported yet, or is off or not running | Why the running DHT holds back its samples after a start: since CR-0w only an on-run's start hold, at most 10 s while its restart lock and start work land, or the crash-loop guard, at most 60 s after a run that lived under a minute (`dirty`), so it's null almost always. `reason` is `dht_sample_suppression_reason`'s label; `remaining_s` is `dht_sample_suppression_seconds`. While it's set the pill can say "Starting" (when nothing else wins and nothing is flowing) | `formatSpan` | Snapshot |
| `stats.uptime_s` | integer (s) | no | Seconds since the pipeline started (`lodestar_start_time_seconds`) | `formatSpan` | Snapshot |
| `stats.paused`, `crawler.paused` | boolean | no | The crawler is paused | — | Snapshot |
| `stats.updated_at` | integer | no | When the numbers were read | `formatDateTime` | — |
| `crawler.state` | string | no | `running` / `paused` / `vpn_down` / `waiting` (icon + text, glossary). `waiting` wins over both: the first crawl waits for the answer to "Do you use a VPN?", or for the restart that applies it (`GET /crawler/start`; X-setup-vpn-first). `crawler.waiting` then says which: `answer` or `restart`. `vpn_down` wins over `paused`: the crawl's interface is down, so nothing is crawled whatever the setting says (X-vpn-bind) | — | Snapshot |
| `crawler.interface` | `{interface: string, state: "up"\|"down", reason: string\|null}` | yes: null = any route (no interface set) | The network interface the crawl is limited to, as this start applied it, and whether it's usable. `reason` (null while up): `missing`, `down`, `no_address`, `bind_failed`, `unsupported` (X-vpn-bind), and on Windows `weak_host_send`, `forwarding`, `host_model_unreadable` (X-vpn-weak-host-check). Its gauge is `lodestar_crawl_interface_up` | Text + icon (glossary) | Snapshot |
| `crawler.since` | integer | no | Last pause or resume; the start when running since then | `formatRelative` | — |
| `crawler.intensity` | string | no | `low` / `balanced` / `aggressive` (`/settings/crawler`'s `intensity`) | — | Snapshot |
| `crawler.intensity_env` | string | yes: null = editable | The variable that sets it | — | — |
| `crawler.dht` | `{bootstrapped: boolean, outstanding: integer, routing_nodes: integer}` | yes: null = DHT off or not started | Routing-table size, queries awaiting an answer (`lodestar_dht_*`) | `formatCount` | Snapshot |
| `crawler.fetch` | `{in_flight, lookups, queued: integer}` | no | Fetches running, peer lookups out, keys waiting | `formatCount` | Snapshot |
| `network.reachable` | boolean | **yes: null = unknown** (DHT off, bootstrapping, or under `min_window_s` since bootstrap or a restart) | Unsolicited inbound DHT queries arrive on the DHT port | Text + icon | Snapshot |
| `network.reason` | string | no | `dht_off`, `bootstrapping`, `measuring`, `unsolicited_queries` (≥ 3 networks), `few_unsolicited_sources` (1–2 networks: not enough), `no_unsolicited_queries` | Text (glossary) | — |
| `network.inbound_queries`, `network.unsolicited_queries` | integer | yes: null until measuring | Queries received in the window, and those from nodes we hadn't sent anything to lately | `formatCount` | Event time (the window) |
| `network.unsolicited_sources` | integer | yes: null until measuring | Distinct networks (/24 or /64) the unsolicited queries came from, at most the 64 most recent; `reachable` needs ≥ 3 | `formatCount` | Event time (the window) |
| `network.measured_s`, `network.min_window_s` (120), `network.window_s` (600) | integer (s) | no | Seconds of evidence; the least before a verdict; the longest looked at | `formatSpan` | — |
| `network.window_started_at` | integer | yes: null before bootstrap | Bootstrap or the last restart | `formatDateTime` | — |
| `network.external` | `{ip: string\|null, port: integer\|null, voters: integer, agreeing: integer}` | ip/port yes: null until ≥ 5 voters and a majority agree | Our address as other nodes report it (BEP 42 `ip`): one vote per /24 or /64, the last 32 voting networks, IPv4 and IPv6 apart (IPv4 wins when both agree on one) | `formatCount` for the counts | Snapshot |
| `network.mapping` | string | no | UPnP / NAT-PMP: `unavailable` (not in this build) | Text | — |
| `sources[].health.harvested_24h`, `.stored_24h` | integer | no | Keys this source was first to report in the last 24 discovery cohorts, and of those, stored | `formatCount` | Discovery cohort |
| `sources[].health.last_run` | integer | yes: null = not started this run | When it last started | `formatRelative` | — |
| `sources[].health.last_error` | string | yes: null = no error | Why it last stopped | Text | — |
| `sources[].health.unverified` | integer | no | BitTorrent keys this source found with claims and no metadata yet, held now: at most 500,000 per source and 2,000,000 in all, each dropped 30 days after a source last reported it | `formatCount` | Store |

### 7.7 Insights at daily grain, removals and repair (B11b)

All **main** (B11b, two PRs): daily grain, removals and repair (part 1);
the stage pages, `export.csv` and the `insights` event (part 2, below).

**Grains.** Hourly rows (`rollup_hour`, `cohort_hour`) are kept for 30
days. A daily job folds whole UTC days that ended more than 30 days ago
into `rollup_day` and `cohort_day` (`day` = Unix time / 86,400). Readers
take the boundary (`insights_state.compacted_before_day`) in the same
read transaction as the rows, so a running compaction never counts a day
twice or drops one. Days below it are read at daily grain (a compacted
day is final), so any range reaching one is bucketed by day. With
Compare, when the previous window reaches a compacted day and the
current one doesn't, both are bucketed by day: a custom range of 7 days
or less then widens to whole UTC days. Late rows
below the boundary (a clock set back, say) are read at once and folded
the next night. Compaction loses nothing: every response over compacted
days equals the one before compaction (§10.17, byte goldens).

**Aggregation kinds** (`lodestar_pipeline::metric::aggregation`; every
code has one, and a code with none is never compacted):

| Code | Metric | Kind | Day value |
|---|---|---|---|
| 1–4 | harvested, rediscovered, dropped, stored | Sum | the hours' sum |
| 5–9 | #48's scrape and search counters | Sum | the hours' sum |
| 10 | `NEWLY_SEARCHABLE` | Sum | the hours' sum |
| 11 | `TIME_TO_SEARCHABLE` (by cohort) | Sum | the cohort day's histogram |
| 12 | `COVERAGE` | Sum | seconds measured in the day |
| 13 | `SEARCHABLE` (gauge) | Last | the day's last hourly snapshot, never a sum |
| 14 | `FUNNEL_EVENTS` | Sum | the hours' sum |
| 15 | `REMOVED` | Sum | the hours' sum |
| 16 | `LATE_RESULTS` (by cohort) | Sum | the cohort day's count |
| 17 | `BY_WORKER` | Sum | the hours' sum |
| 18 | `WORKER_LEASES` | Sum | the hours' sum |
| cohort rows | every stage and loss | Sum | the cohort day's counts |

**New codes.**

| Code | Name | Dim / key | Written by | Time base |
|---|---|---|---|---|
| 14 | `FUNNEL_EVENTS` | dim = `Stage` code, key = `Loss` code (0 for a stage reached) | the writer, from the funnel rows it flushes, at the flush hour. Crawl keys only: a start-time refetch of an incomplete import writes no funnel row (B-refetch-funnel) | Event time (within the 5 s flush, 10 s if it is late) |
| 15 | `REMOVED` | dim = content type, or 255 `UNCLASSIFIED`; key 0 | the store's `torrents_removed` trigger, for a searchable torrent deleted by any path | Event time (the delete) |
| 16 | `LATE_RESULTS` | dim = the source that found the key first (the coordinator's own record); key 0 | the remote intake, when it commits a late result (plan Q7, [WK-9](decisions/2026-11-07-WK-9.md)): a key whose first lease already ended with a terminal outcome. The funnel then reconciles as harvested = Σ terminal − `LATE_RESULTS` + in flight | Discovery cohort |
| 17 | `BY_WORKER` | dim = the remote worker's id, from its authenticated session (never its payload); key = `metric << 16 \| dim << 8 \| key` of the counter's own metric, dim and key | the remote intake, beside the fleet's own row for the same counter, under its bounds ([WK-9b](decisions/2026-11-07-WK-9b.md)): only `REDISCOVERED`, `DROPPED`, `SCRAPED` and `DHT_SCRAPES`, each in its own dim and key domain; hours from 24 back to now on the coordinator's clock after offset correction; at most 32 distinct rows a day, all workers together; at most 2³² per row per worker per hour | Event time (the worker's hour, corrected) |
| 18 | `WORKER_LEASES` | dim = the worker id (0 = the built-in worker); key 0 granted, 1 marginal, 2 committed, 3 lost, 4 rediscovered, 5 dropped, 6 claimed private (`lodestar_pipeline::marginal::key`) | the coordinator ([WK-15](decisions/2026-11-07-WK-15.md)), only while a cluster server serves (a single machine writes none): keys 0–3 from its lease events; keys 4 and 5 by the remote intake, a remote worker's own `REDISCOVERED` and `DROPPED` counters as `Admit` let them in, beside their `BY_WORKER` rows (which stay the source of truth); key 6 by the remote intake, one for each result a remote worker marked private (BEP 27) when it takes the batch: such results are never re-verified ([WK-13b](decisions/2026-11-30-WK-13b.md)). Never a metric a worker's `Counters` may name. Granted: a key's first grant (harvested). Marginal: a lease that ended, committed or lost, with no other worker (the built-in one included) having claimed the key while it was in flight, for the worker that found it; keys in flight and leases restored across a restart aren't counted, so it mostly under-counts (three narrow over-counts: [X-wk15-nits](decisions/2026-11-07-X-wk15-nits.md)). Keys the local intake refuses as blocked count as the built-in worker's granted, marginal and lost, as the funnel's harvested and lost. Committed and lost: a lease's end. Keys 0–6 are append only | Granted and marginal: discovery time (the lease's `discovered_at`). Committed and lost: event time (the lease's end). Rediscovered and dropped: the worker's hour, corrected, as metric 17. Claimed private: event time (the batch taken) |

**`insights_state`** (one row each): `compacted_before_day`,
`last_compaction_at` (Unix seconds, 0 = never), `funnel_events_since_hour`
(the first hour metric 14 counts; buckets before it are unknown, never 0; 0 on a store created with V11)
and `imported` (searchable imports: seeded at the V11 upgrade, raised by
each searchable range, lowered by the trigger).

**Refetches stay out of the funnel** (B-refetch-funnel). At each start the
pipeline queues up to 50,000 incomplete imports (`FILES_PARTIAL`) to fetch
their file lists. They aren't crawl discoveries, so neither the cohort
funnel (`cohort_hour`) nor `FUNNEL_EVENTS` nor the `STORED` rollup counts
their peer found, fetched, stored or lost; the record is still completed.
They show in the gate's counters (mostly `already_stored`, and any other
exclusion a fetch can meet; never `origin="network"`) and in the fetch
pool's own counters (`fetch_*`, which count every fetch).

**Removals** are lifecycle events (§10.9.3): a searchable torrent deleted
(a filter relabel, `delete_torrents`, retention) is counted in
`REMOVED`; the funnel's final cohorts never change. The Index page reads
them (part 2).

**`lodestar rollup --repair`** (offline; also run by the server at start
after an unclean stop, over the 72 h before the store's last activity)
recounts from `torrents` and `index_watermark_hour`, and never lowers a
total (a per-type or per-source cell in a replaced hour follows the
current classification; a raised Searchable cell replaces its cohort's
histogram with midpoint approximations):

| Rebuilt | From |
|---|---|
| Cohort Stored, by (cohort, source) | torrents' `discovered_at` hour and `first_source`, imports excluded |
| `STORED` per hour, by source | `metadata_at` hour, imports excluded (the writer counts at the same hour since B11b) |
| `NEWLY_SEARCHABLE` per hour, by type and import | the first watermark row covering each id |
| Cohort Searchable and its `TIME_TO_SEARCHABLE` histogram | the same, the delay taken to the watermark hour's midpoint (≤ 30 min off) |
| `imported` (the command only) | `count_flagged_searchable(IMPORTED)` |

**Never rebuilt:** pre-storage counts (harvested, peer found, fetched,
losses, keys reported, rediscovered, dropped, `FUNNEL_EVENTS`), coverage,
gauges (`SEARCHABLE`) and torrents indexed before searchable time was
tracked (hour 0). After compaction, hourly detail older than 30 days is
gone: hour buckets, hourly finality and hourly repair.

#### Stage pages (§10.9.5)

`GET /insights/{discover|fetch|understand|index|serve}?range=&from=&to=&compare=&reason=`.
The overview's range rules and `400`s; `reason` is a §6.4 loss name
(else `400` with `field: "reason"`), accepted on every page and read by
Fetch only (the others ignore it, and share a cache entry). Each answers `{range, updated_at, stale, kpi, trend[],
<sections>}`, plus `previous: {kpi, range, trend}` with `compare=1` (its
snapshot fields null). Rollups and snapshots only; cached per (query,
stage, reason, last flush). A trend count is **null where nothing was
measured** (no coverage row), and fetch, loss and block counts are also
null before `funnel_events_since_hour`. Adult is left out of every
per-type list while hidden (totals count it, as on the overview).

| Page | Field | Source | Time base |
|---|---|---|---|
| Discover | `kpi.reported`, `.rediscovered`, `.dropped`; `trend[].reported`…; `by_source[]` | metrics 1, 2, 3 (dim = source) | Event time |
| Discover | `kpi.harvested`, `trend[].harvested` | cohort harvested (first harvests, ≈) | Discovery cohort |
| Discover | `by_strategy[]`: the DHT's `sample`, `get_peers`, `announce`, `lookup`, `refetch` from any source, otherwise `<plugin>:<n>` (that plugin's own code) | metric 1's key: volume, not yield | Event time |
| Discover | `kpi.dht_nodes`, `kpi.reply_ratio` | the DHT now (`/crawler`'s routing nodes; `/metrics`' `dht_reply_ratio`: answered share of resolved queries since start, null until a query resolves, and left out of `/metrics` until then) | Snapshot |
| Discover | `kpi.bep51_sample_yield`, `.keyspace_coverage`, `.seen_filter_load`; `by_ip_family` | **null** until the DHT counts samples / reports coverage and the filter's load; until leases carry the address family | — |
| Fetch | `kpi.fetched`, `.lost`; `trend[]`; `losses[]` (count and share of all losses, by reason) | metric 14 (dims `Fetched`, `Lost`; `reason` filters `lost` and `losses`) | Event time |
| Discover | `by_worker[]`: `worker` (0 = this server's crawler), `granted`, `marginal` (≈: its finds no other worker claimed while in flight, counted as their leases end), `rediscovered`, `dropped`. Left out unless a remote worker counted something in the range (a single machine shows none). The built-in crawler's rediscovered and dropped are the fleet's totals less the remote workers' | metric 18 (granted, marginal; rediscovered and dropped, keys 4 and 5, for remote workers). Metric 17 isn't read: up to 256 rows an hour is too many for the 50 ms budget | Granted, marginal: discovery time; rediscovered, dropped: event time |
| Fetch | `by_worker[]`: `worker`, `committed`, `lost` (any reason: `reason` doesn't narrow it), `claimed_private` (results it marked private, never re-verified), for workers that ended a lease in the range. Left out as Discover's is | metric 18 (committed, lost, claimed private) | Event time |
| Fetch | `funnel[]`, `funnel_total` | the overview's cohort funnel (`reason` keeps only that loss) | Discovery cohort |
| Fetch | `kpi.queue_depth`, `.in_flight` | `/stats`' `queue_depth`, `/crawler`'s `fetch.in_flight` | Snapshot |
| Fetch | `kpi.queue_age_s`, `.utp_share`, `.mse_share`, `.fetch_latency_p50_ms`/`_p95_ms`, `.limiter_rejections`, `.ephemeral_port_pressure` | **null** until the pool reports queue age, transport and encryption outcomes, a latency histogram, limiter and port counters | — |
| Understand | `kpi.stored`, `trend[].stored` | metric 4 | Event time |
| Understand | `kpi.blocked`, `trend[].blocked` | metric 14, `Lost` × `Blocked` (counts only) | Event time |
| Understand | `kpi.newly_searchable`, `by_content_type[]`, `by_group[]` | metric 10, key 0: crawled only (IMP-5) | Event time |
| Understand | `kpi.parser_confidence`, `.junk_distribution`, `.resolution_rate`, `.recent_corrections` | **null** until confidence and junk rollups, a resolution counter and a corrections counter | — |
| Index | `kpi.searchable`, `.index_lag_s`, `.data_bytes`, `.disk_free_bytes` (null where it can't be read), `.rebuild` (`building`/`finishing`/`swapping`/`failed`, null with none) | `/stats`; the serving handle | Snapshot |
| Index | `kpi.new_searchable`, `kpi.removed`, `removed_by_type[]`; `trend[].new_searchable`, `.removed` | metrics 10 (key 0: crawled only), 15 (removals of imports included; an `import_removed` annotation explains them) | Event time |
| Index | `kpi.new_searchable_imported`, `trend[].new_searchable_imported` | metric 10, key 1 (IMP-5) | Event time |
| Index | `trend[].searchable` | metric 13, the bucket's last snapshot (null with none) | Snapshot per bucket |
| Index | `kpi.sizes`, `.projection_days`, `.segments`, `.merges`, `.file_index_coverage`, `.scrape_coverage`, `.scrape_freshness_s`; `trackers` | **null** until per-part sizes, a data-size growth rate (for `.projection_days`; free space is measured), index segment and merge counts, file-index coverage and swarm rollups are measured | — |
| Serve | `kpi.searches`, `.zero_result_rate`, `.latency_p50_ms`, `.latency_p95_ms`; `trend[].searches`, `.zero_results` | metrics 8 (key 0 with results, 1 with none, 2 failed) and 9 (latency buckets), as §6.7 and the overview's `serve` read them. A trend bucket with no searches is 0 where the crawler measured it and null where it didn't (the gap rule: a paused hour is a gap even if searches were possible). Hours before #48's counters read as 0, not null (X-crfix-api-insights) | Event time |
| Serve | `kpi.cancel_rate`, `.facet_sampling_rate`, `.alerts_fired`, `.notifications_delivered`, `.notification_failures`, `.sends`; `top_queries`, `top_zero_result_queries` | **null** until cancel and facet-sampling counters, B9's alert counts, notification and send counters, and a query-logging setting (logging is off by default and nothing writes the log yet) | — |

#### `GET /insights/workers/summary`

The top bar's fleet pill (§19.7, [WK-15](decisions/2026-11-07-WK-15.md)). Signed in. `{fleet: null}` when no remote worker has joined, or no cluster runs: the pill shows nothing new. Otherwise `fleet`:

| Field | Meaning | Source | Time base |
|---|---|---|---|
| `workers` | remote workers doing work: `online` + `draining` (the pill's "3 workers") | `/workers`' list | Snapshot |
| `online`, `draining`, `paused`, `offline` | remote workers in each state (disjoint; the built-in worker is never counted) | `/workers`' `status` | Snapshot |
| `stored_per_hour` | torrents the whole fleet, the built-in crawler included, newly stored in the last full UTC hour (the "4.2k/h"), as the overview's `ingest_per_hour`; 0 when the crawler ran that hour without one, null when nothing measured it | metric 4 (`STORED`), all dims; metric 12 dim 1 for 0 vs null | The last full hour |

Counts only: no worker name, address, id or key.

#### `GET /insights/export.csv?panel=&range=&from=&to=&compare=&reason=`

`panel` ∈ `trend`, `funnel`, `losses`, `segments.by_group`,
`segments.by_content_type`, `segments.by_source`, `exceptions`,
`annotations` (the overview's) and `discover.trend`, `discover.by_source`,
`discover.by_strategy`, `fetch.trend`, `fetch.losses`, `fetch.funnel`,
`understand.trend`, `understand.by_content_type`, `understand.by_group`,
`index.trend`, `index.removed_by_type`, `serve.trend`; anything else is a
`400` with `field: "panel"`. The rows are the panel endpoint's own JSON
(the same builder and cache entry). RFC 4180, `\r\n`, a header of field
names: `period` (`current`, or `previous` with `compare=1` where the panel
has one), then the fields sorted (but `annotations`: `at`, `kind`, `text`,
then the `import.*` fields, so readers of the pre-IMP-5 columns by position
keep working; B-refetch-funnel), any field beyond a panel's own after them,
nested objects as `parent.child`, and
each time (`at`, `cohort`, `since`) followed by an ISO-8601 `…_utc`. A
panel's header is the same whether or not it has rows. Numbers raw (ratios
0–1, times in Unix seconds), **null empty, never 0**; text through
`export::csv_cell` (`'` before a leading `=`, `+`, `-`, `@`, tab or CR;
controls and bidi formatting as `\u{…}`; quoted with a comma or a quote).
Headers: `text/csv; charset=utf-8; header=present`, `attachment;
filename="lodestar-insights-<panel>-<from>-<to>.csv"`, `no-store`,
`nosniff`. `reason` is checked as on the stage pages and filters the
`fetch.*` panels as Fetch does.

#### `event: insights`

Every 30 s while anyone subscribes: `{stages, updated_at}`, the default
`7d` overview's stage numbers; `stages.fetch`, `.index` and `.serve` are
nullable as in §7.5. A client showing another range refetches its own on
each event. The overview is built only while a stream with the topic (or
with no `topics`, which means all) is open.

### 7.8 Digest preview (B11c)

`GET /digest/preview?period=daily|weekly` (default `weekly`), **main**
(B11c). Behind a session. One `overview` read with `range=24h` (daily) or
`7d` (weekly) and `compare=1` under the request's "Show adult content",
rendered in English as plain text and simple HTML (§10.9.7). A bad `period`
is a `400 bad_parameter` with `field: "period"`; `503 insights_unavailable`
without Insights. JSON only: the client shows `html` only in an
`<iframe sandbox srcdoc>` (no `allow-scripts`, no `allow-same-origin`) and
`text` in a `<pre>`. The digest the dispatcher sends (X-notify-dispatch-c)
is the same render at send time, under the server's "Show adult content":
`subject` as the title, `text` as the body, and `html` as email's HTML
part. Its links stay root-relative until there is a public address.

| Field | Type | Nullable | Notes |
|---|---|---|---|
| `generated_at` | integer | no | The overview's `updated_at` |
| `html` | string | no | A complete document, ≤ 96 KiB: no script, style, image, external URL, event handler or colour; `style="text-align:right"` on number cells is the only style |
| `period` | `"daily"\|"weekly"` | no | |
| `range` | as `overview.range` | no | The range the digest read |
| `subject` | string | no | ≤ 120 characters: `Lodestar daily digest: Oct 22, 2026` or `Lodestar weekly digest: Oct 15, 2026 – Oct 22, 2026` (`formatDate`, UTC) |
| `text` | string | no | Plain UTF-8, `\n` line ends, ≤ 4,000 bytes |

What the digest prints, from the overview and nothing else (no sums, rates,
Δs or store reads here):

| Line | Field | Formatter | Null |
|---|---|---|---|
| Searchable torrents | `kpi.searchable`, Δ `kpi.searchable_delta` | `formatCount`, `formatDelta` | `—` |
| New searchable | `kpi.new_searchable`, Δ `kpi.new_searchable_delta` | `formatCount`, `formatDelta` | (never null) |
| + N imported | `kpi.new_searchable_imported` | `formatCount`, as "+ N imported" on a line under New searchable, never added into it or its Δ (B-refetch-funnel) | 0: the line is left out |
| Yield | `kpi.yield`, Δ `kpi.yield_delta` | `formatPercent` f = 1, `formatDelta` points ("−3.2 points") | `— (No completed cohorts yet)` |
| Time to searchable | `kpi.time_to_searchable_p50_s` and `_p95_s`, Δs `…_delta_s` | `≈` + `formatSpan`, `formatDelta` in `formatSpan`'s unit | `— (No completed cohorts yet)` |
| Health | `kpi.health.{state, reason}` | text | no reason: the state alone |
| Funnel | `funnel_total.{cohorts, final_cohorts, stages, conversion}` | `formatCount` (Harvested `≈`), `formatPercent` f = 1 | a null conversion prints `—` |
| Biggest losses | the three largest non-zero `funnel_total.loss_share` | `formatPercent` f = 0 | none: "No losses." |
| Top movers | `insights::segment_movers(segments, previous.segments, 3)` | `formatDelta` | no `previous`, or none moved: the section is left out |
| Needs attention | `exceptions[]` | a fixed phrase per known `kind`; its `value` in the `unit`'s formatter (`s` → `formatSpan`, `torrents` → `formatCount`, `ratio` → `formatPercent`, `rows` → `formatCount`) | an unknown kind: "Needs attention: <kind>." |

A Δ that is null prints nothing, and with no Δ at all the "vs previous …"
header is left off. A Δ shows its sign (U+2212 for minus) and `▲`/`▼`, never
colour (`<span aria-hidden="true">` in the HTML). Any string from the
response that isn't a constant (segment keys, exception kinds, a health
reason) is cleaned first: controls, bidi formatting characters and line
separators removed, cut to 64 characters with `…`. Links are root-relative:
`/insights?range=<24h|7d>&compare=1`, and an exception's `fix` as
`/insights/<target>` (`stage`) or `/settings/<target>` (`settings`) only
when `target` matches `^[a-z_]{1,32}$`.


## CR-0 DHT operational diagnostics (2026-10-25)

These Prometheus series are aggregate, without endpoint/hash labels. Gauges reflect the latest actor maintenance turn; counters are cumulative for the process.

| Series | Meaning |
|---|---|
| `dht_routing_nodes` | Gauge, nodes: the routing-table size, IPv4 and IPv6 tables together (the status page's and `/crawler`'s routing nodes). A node that stops answering keeps its slot until a verified node replaces it, so this doesn't fall when the network goes away. 0 before the first node answers, and absent with the DHT off. |
| `dht_routing_good_nodes` | Gauge, nodes: those of them good, meaning they answered us within the last 15 minutes. Queries don't affect it. Falls to 0 within 15 minutes of the node no longer hearing answers from its peers (a VPN restart, a lost route) and climbs back as they answer again, so it tells a table that collapsed or never filled from a slow start. Never above `dht_routing_nodes`. Absent with the DHT off. ([X-routing-table-metric](decisions/2026-11-15-X-routing-table-metric.md)) |
| `dht_sample_cooling`, `dht_sample_inflight` | Cooldown obligations (also indexed expiry entries) and reserved transactions; their sum stays at most 200,000. |
| `dht_sample_frontier` | Gauge, nodes: queued sample candidates. It counts the frontier (new candidates, at most 20,000) and, with `dht.sample_backoff_escalate` on, the held queue too (candidates that already hold a table record and go first, at most 20,000: X-escalate-full-table), so it reaches at most 20,000 with the switch off and 40,000 with it on. The soak collector bounds it by `dht_switch{switch="sample_backoff_escalate"}`, and by 40,000 when it can't read that gauge. ([X-cr-round1-day1-fixes](decisions/2026-12-04-X-cr-round1-day1-fixes.md)) |
| `dht_sample_suppression_seconds` | Gauge, seconds until sampling may start. 0 in production, except for at most 10 s after a start while the restart proof's lock and start work land, and at most 60 s in a crash loop (the last run lived under a minute: reason `dirty`) (CR-0w; owner §2.77: no start wait). A test fixture's start delay too long for the clock reads `u64::MAX` (never). Zero permits sampling; it does not promise spare capacity. ([CR-0w](decisions/2026-11-27-CR-0w.md)) |
| `dht_sample_deferred_total`, `dht_sample_stale_total` | Capacity deferrals and rejected sampler completion tokens. Deferrals are backpressure, not lost hashes. |
| `dht_sample_full_seconds_total` | Counter, seconds: time the sampler couldn't admit any node while sampling was allowed (not paused, past the start hold), checked once a maintenance tick. With `dht.sampler_cooldown_split` off that is a table full of cooldowns and reservations; on, it is a full table whose cooldowns can't move to the spill filter. Counts with the switch on or off, so both arms of an A/B have it; the plan's "sampler-full time". Time in the start hold or the crash-loop guard isn't counted (`dht_sample_suppression_seconds` shows it: at most 10 s, or 60 s in a crash loop, since CR-0w). ([X-sampler-cooldown-split](decisions/2026-11-20-X-sampler-cooldown-split.md)) |
| `dht_sample_spill_slots` | Gauge, slots: spill filter slots in use with `dht.sampler_cooldown_split` on, of 8,388,608 (32 MiB, allocated when the table first fills); 0 with it off. Ended slots count until the sweep clears them (a pass every 17 minutes). Past 15/16 (7,864,320) the sampler stops moving cooldowns out and its table behaves as with the switch off, so a value near that line means the filter is the limit. ([X-sampler-cooldown-split](decisions/2026-11-20-X-sampler-cooldown-split.md)) |
| `dht_sample_cooling_reason{reason}` | Gauge, nodes: the sampler's cooldowns (`dht_sample_cooling`) by why they began. The reasons are a fixed set named from the code, never from network input: `interval` (an answer: the node's interval, times `dht.sample_interval_scale`), `unsupported` (a reply without both BEP 51 fields or with an interval over 6 h, or a KRPC 204: 6 h), `timeout` (no reply: 6 h), `error` (an error reply other than 204: 6 h), `first_failure` (with `dht.sample_backoff_escalate` on, a first failure's 300 s backoff, a timeout or an error; then `timeout` and `error` count only the second failure in a row; always 0 with it off), `restored` (restored by the restart proof) and `sealed` (in flight at a clean stop, sealed by the restart proof; the seal comes after the last maintenance tick, so a scrape almost never sees it, and after a restart these are `restored`). They sum to `dht_sample_cooling` as of each maintenance tick (a scrape can straddle a tick). The reasons don't survive a restart: every cooldown the snapshot keeps comes back as `restored`, for up to 6 h. Not counted: a remembered streak whose short cooldown ended (it isn't cooling; it holds a table place, so it's in neither this nor `dht_sample_inflight`), and cooldowns moved to the spill filter (`dht_sample_spill_slots`). A run where `timeout`, `error` and `first_failure` approach the whole of `dht_sample_cooling` is the starvation X-sampler-frontier-starve found (read it more than 6 h after a restart, or count `restored` in). ([X-sample-cooling-metric](decisions/2026-11-22-X-sample-cooling-metric.md)) |
| `dht_sample_failures_total` | Counter, samples: BEP 51 samples that failed: timeouts and error replies (a 204 included). A sample in flight at a clean stop is sealed, not failed. ([X-sample-cooling-metric](decisions/2026-11-22-X-sample-cooling-metric.md)) |
| `dht_sample_known` | Gauge, nodes: records in the BEP 51 sampler's table (at most 200,000): its cooldowns, its streaks and its samples in flight, so `dht_sample_cooling` + `dht_sample_struck` + `dht_sample_inflight` as of each maintenance tick. Candidates waiting in the frontier and cooldowns moved to the spill filter aren't records. A value near 200,000 is a full table: read `dht_sample_full_seconds_total` beside it. ([X-sampler-streak-metrics](decisions/2026-12-09-X-sampler-streak-metrics.md)) |
| `dht_sample_struck` | Gauge, nodes: with `dht.sample_backoff_escalate` on, streaks whose first failure's 300 s cooldown ended. The node may be sampled again; the record holds its table place until the streak ends, at most 6 h after the failure, when the cooldown it replaces would have ended. Not in `dht_sample_cooling`. Always 0 with the switch off. A value that holds most of `dht_sample_known` is the stall the escalation lane found (runner records r14, L3): table places held by streaks the sampler isn't getting back to. ([X-sampler-streak-metrics](decisions/2026-12-09-X-sampler-streak-metrics.md)) |
| `dht_sample_streak_events_total{event}` | Counter, streaks: with `dht.sample_backoff_escalate` on, how each streak began and ended. The events are a fixed set named from the code, never from network input: `started` (a first failure in a row, a timeout or an error, cooled 300 s), and its endings: `escalated` (a second failure in a row: it cooled the full 6 h), `answered` (a completion: an answer, a reply without the BEP 51 fields, or a 204), `expired` (6 h after the failure with no second sample, or with one never sent), `spilled` (a full table with `dht.sampler_cooldown_split` on moved it to the spill filter as the cooldown it stands in for), `sealed` (in flight at a clean stop; the restart proof sealed it as a cooldown after the last maintenance tick, so a scrape almost never sees it) and `dropped` (cleared another way: a restored restriction over it, or a table a restore left over its bound; neither happens in practice). Every streak ends in exactly one, so `started` is the endings' sum plus the streaks still held (the `first_failure` cooldowns, `dht_sample_struck`, and their samples in flight) as of each maintenance tick. All 0 with the switch off; counted from the process's start, and streaks don't survive a restart. ([X-sampler-streak-metrics](decisions/2026-12-09-X-sampler-streak-metrics.md)) |
| `dht_peer_admitted_total`, `dht_peer_rejected_total` | Actor ownership accepted/rejected. Source-command channel rejection happens before actor admission and is not in this actor counter. |
| `dht_peer_active`, `dht_peer_queued` | Logical owned requests, across configured families; combined cap the slots (`dht_lookup_slots_capacity`: 32, or the preset's with `dht.preset_slots`). |
| `dht_peer_cancelled_total` | Active requests cleaned up after receiver drop; queued drops never become active. |
| `dht_peer_queued_dropped_total{reason}` | Admitted requests dropped from the queue before they started: `caller_closed` (the caller dropped its receiver) or `paused` (the pause dropped them). Counted whether or not coordinated admission is on. |
| `dht_lookup_scheduled` | Lookup legs with a scheduled continuation, including those awaiting replies. |
| `dht_lookup_deadlines_total` | Lookup legs terminated at their deadline, including maintenance/scrapes. |

`dht_lookups_completed_total` counts terminal owned requests, including empty results; a request whose caller cancelled it counts only in `dht_peer_cancelled_total` (CR-0f). It is not a metadata-yield counter. Every admitted request ends in exactly one of `dht_lookups_completed_total` (owned), `dht_peer_cancelled_total` or `dht_peer_queued_dropped_total`, or is still counted by `dht_peer_active` or `dht_peer_queued`; requests still held at shutdown are the exception. The typed `dht.socket_buffers` startup event reports the existing 4 MiB receive-buffer request, `send_requested=0` (retain the system default), kernel readback for both buffers, and set/read errors per socket. Zero readback with `read_errors > 0` means unknown. OS accounting may differ; do not infer packet drops from grants. Kernel drop counts remain unavailable unless separately collected. Since CR-0w no start waits, so there is no startup suppression to exclude; the warm-up still is (owner §2.34 O1, as amended by §2.77).


## CR-0d restart proof (2026-10-30)

With `dht.safe_restart` on (the default since CR-0w), a clean restart honours every per-node restriction the last run recorded (`docs/decisions/2026-10-30-CR-0d.md`), so it doesn't ask those nodes again early. Every start samples at once, resumed or not: a start that can't resume restores nothing, and no blanket gate carries over a restart (owner §2.77, [CR-0w](decisions/2026-11-27-CR-0w.md)). These series say which happened and why. They are aggregate, with no endpoint labels.

| Series | Meaning |
|---|---|
| `dht_sample_suppression_reason{reason}` | Gauge, 1 for this run's reason and 0 for the rest: the restart proof's outcome, kept as a diagnostic. No reason holds sampling, except `dirty` for at most a minute in a crash loop (CR-0w). `resumed` means the proof held and the last run's restrictions were restored. `off` means the switch is off or there's no data directory. Every other label means this run restored nothing (`invalidate_failed` aside): `locked` (another process holds the data directory, or the filesystem has no locks; the run samples after at most 10 s and, if it gets the lock after it has sampled, restores nothing and keeps this label; it also covers any resume that landed after the first sample, from a slow disk or a rerun start job), `first_start`, `corrupt`, `version`, `dirty` (the last run didn't stop cleanly; if it lived under a minute, a crash loop, this run holds samples until a minute after that run's start, and `dht_sample_suppression_seconds` shows the wait), `off_run`, `data_dir`, `node_identity`, `foreign_run`, `snapshot_mismatch`, `no_witness`, `generation` (a restored backup), `horizon_changed`, `clock_backward`, `stale` (more than six hours since the last clean stop), `invalidate_failed` (a write the proof needs hadn't landed at start: the run samples with whatever it restored, retries the write, and commits at shutdown only once it lands, when the label becomes the start's own). |
| `dht_restart_obligations_restored` | Restrictions seeded from the last clean stop; 0 when this run didn't resume. |
| `dht_restart_obligations_pending` | Restored restrictions still cooling. |
| `dht_restart_obligations_refused_total`, `dht_restart_obligations_honoured_total` | Candidates a restored restriction turned away, and restored restrictions that expired unsampled. Monitoring only: the proof that restrictions are honoured is the wire-level test, not these counters. |
| `dht_restart_persist_errors_total{step}` | Restart-proof write failures by step: `lock`, `witness`, `invalidate`, `state_bin`, `snapshot`, `marker`. Failures never hold sampling; they cost the next start its resume, or this run its commit until a retry lands. |

`dht_sample_suppression_seconds` reads 0 once the start work lands, whatever the reason, except in a crash loop (at most 60 s); before it lands, at most 10 s. No restored gate holds. Typed events: `dht.restart_check` at start (mode, reason, the previous marker, generation, counts; `mode=suppress` now means a run that restored nothing, not a wait), `dht.restart_commit` at shutdown (ok, duration, entries) and `dht.restart_persist_failed` (Warn, step). A resumed run's sample yield in its first hours can still differ from an unproven run's, which re-asks nodes the last run had cooling: report the reason with any A/B window.

## Hardened baseline diagnostics (October 27)

See [the diagnostic boundary contract](decisions/2026-10-27-soak-diagnostics.md).
New metrics preserve the existing scheduling and attempt definitions:

| Metric | Meaning |
| --- | --- |
| `dht_peer_rejection_reasons_total{reason}` | Exclusive `caller_closed`, `paused`, `capacity` partition of actor rejection |
| `dht_peer_capacity_rejections_total{source}` | The `capacity` reason above split by which request the caller made, a fixed set from the code: `final` (a final request without a permit: the pool's lookups, `request_peers_asked`, with `dht.coordinated_admission` off, or for a private key, and any other caller's `request_peers_with`), `final_coordinated` (the same holding an admission permit), `stream` (a streaming request without a permit: the pool's streaming lookups, `request_session_asked` with `dht.streaming_peers`, and any other caller's `request_session`) and `stream_coordinated` (the same holding a permit). The four sum to `dht_peer_rejection_reasons_total{reason="capacity"}`; a scrape taken while refusals are being counted can see them briefly differ. Paused and caller-closed refusals aren't counted here. All four are exported, at 0 until counted. ([X-capacity-rejection-source](decisions/2026-12-08-X-capacity-rejection-source.md)) |
| `dht_peer_capacity_rejections_by_ask_total{kind,class}` | The same `capacity` reason split by why the caller asked, a fixed set from the code. For the fetch pool's requests (either finder, streaming or not, with or without a permit), `kind` is the pool's own wait kind as in `fetch_admission_waits_total` (`arrival`, `retry` or `requeue`; without coordinated admission a key that waited in the pool's backlog for a free lookup is sent as `retry`, and `requeue` needs coordinated admission) and `class` the queue the lookup went out from as in `fetch_admission_grants_total` (`interactive`, `background` or `hinted`): nine series. Any other caller (the reverifier's refetch) is `kind="other",class="none"`. The ten sum to `dht_peer_rejection_reasons_total{reason="capacity"}`, as `{source}` does; a scrape taken while refusals are being counted can see them briefly differ. Paused and caller-closed refusals aren't counted here. All ten are exported, at 0 until counted. Counts only: admission, scheduling and the pool are unchanged. ([X-capacity-source-by-pool-reason](decisions/2026-12-09-X-capacity-source-by-pool-reason.md)) |
| `dht_peer_ack_failed_total` | Ownership acknowledgment lost before queue insertion |
| `dht_peer_command_full_total`, `dht_peer_command_closed_total` | Handoff failed before actor admission |
| `fetch_finder_full_total`, `fetch_finder_closed_total` | Pool-to-finder handoff failures |
| `fetch_lookup_unaccepted_total` | Request finishes/times out without observed accepted ownership, including no finder channel |
| `fetch_retry_unaccepted_total` | Repeated entry-lifetime request with zero accepted attempts |
| `fetch_evicted_service_total{stage}` | Furthest known service: `unaccepted`, `lookup`, `peers`, `fetch` |

These are event counts, not unique hashes, network attempts or cohort conversion.
No endpoint/hash/query labels are introduced. Restored entries lack historical
peer/fetch flags; do not interpret eviction categories as complete cross-restart
history. All absent measurements remain unknown.


## Coordinated admission (CR-ADM, 2026-10-30)

These series count only with `dht.coordinated_admission` on ([the decision](decisions/2026-10-30-CR-ADM.md)); with it off they're exported and stay 0. A permit is one logical peer request's slot at one finder, covering every address family; the DHT has as many as `dht_lookup_slots_capacity` says. These are event counts, not unique hashes, network attempts or cohort conversion. The existing admission counters keep their meaning.

| Series | Meaning |
|---|---|
| `fetch_admission_waits_total{kind}` | A key due a lookup that joined the permission queue instead of being granted at once. `kind` is `arrival` (a discovery or a restored key), `retry` (after back-off) or `requeue` (after a refusal, a lost acknowledgment or a pause drop). |
| `fetch_admission_wait_cancelled_total{reason}` | Waiters that left without a request: `evicted`, or `peers` (peers arrived first). No network attempt is made. |
| `fetch_admission_wakeups_total` | Times a permit returned while the pool was idle woke it. One wakeup can grant several waiters; a grant the pool makes on seeing a completion itself needs none. |
| `fetch_admission_grants_total{kind,class}` | Requests granted permits, by `kind` as above and `class` `interactive` or `background`. |
| `fetch_admission_refusals_total{reason}` | Requests that held permits but weren't accepted: `refused` (the actor answered no; its reason is in `dht_peer_rejection_reasons_total`) or `unacknowledged` (the handoff or acknowledgment was lost). Neither uses an attempt or a back-off. |
| `fetch_admission_holds_total` | 1 s holds on a finder after a refusal. |
| `fetch_admission_permit_returns_total{boundary}` | Permits returned in the pool: `finder_full` and `finder_closed` (granted, never delivered), and `unused` (never granted: kept back from a wakeup or a partial grant and given back on a hold, a pause, shutdown or an empty queue, or taken for a waiter that had run out of attempts). |
| `dht_peer_permit_returns_total{boundary}` | Permits returned in the actor: `completed`, `cancelled_queued`, `cancelled_active`, `paused`, `refused`, `ack_failed`, `handoff_failed`, `shutdown`. |
| `fetch_admission_waiters` | Gauge: keys waiting for a lookup now. |
| `fetch_admission_permits_in_use` | Gauge: permits granted requests hold now, across finders. |
| `fetch_admission_oldest_wait_seconds` | Gauge: seconds the longest-waiting head of an admission queue (interactive, background or CR-HINT-FIRST's T1) has waited in it for a permit, refreshed with the pool's other gauges; 0 with none waiting. Every queue stays in stamp order, so a head is its queue's oldest and under a backlog this is the FIFO's wait: a key leaving T1 for background counts from when it joined background, and a key put back at the front (a refusal, a lost acknowledgment, work dropped by a pause) is stamped no later than the head it goes before, so a pause doesn't reset the reading ([X-admission-wait-gauge](decisions/2026-12-15-X-admission-wait-gauge.md)). The fresh band in front of the background FIFO counts too: its head is its oldest key, so the gauge reads a backlogged key's whole wait. The default band never ages; with a finite age, a key that ages into the FIFO keeps its band stamp, and the FIFO's head can read up to that age younger than a band key queued behind it ([X-latency-searchable](decisions/2026-12-15-X-latency-searchable.md)). |
| `fetch_admission_backlog` | Gauge: 1 while the admission backlog regime holds, else 0. It begins when the oldest admission wait reaches 120 s or a waiting key is evicted (`fetch_admission_wait_cancelled_total{reason="evicted"}`), and ends only once the oldest wait has stayed under 30 s for 300 s with no waiting key evicted, so evicting old waiters can't end it. With coordinated admission off it stays 0 ([X-latency-searchable](decisions/2026-12-15-X-latency-searchable.md)). |
| `fetch_admission_backlog_entered_total` | Times the backlog regime began; with the gauge, it shows how often the regime flaps. |
| `fetch_admission_backlog_seconds_total` | Seconds spent in the backlog regime, counted from each backlog's dated start (never before the previous one ended), so a run's share of time in backlog is its increase over the run's length. The pool updates it on its loop turns, so an idle pool still in backlog adds the idle time on its next turn. |

With one finder (the DHT), `fetch_admission_grants_total` = `dht_peer_permit_returns_total` + `fetch_admission_permit_returns_total{boundary=~"finder_full|finder_closed"}` + `fetch_admission_permits_in_use`. A persistent gap means a leaked or duplicated permit; a brief one is a permit in transit between the pool and the actor. At shutdown, a request still in the DHT plugin's channel returns its permit without being counted.

## Responder hints (CR-1a-H, 2026-10-30)

These series count only with `dht.responder_hints` on ([the decision](decisions/2026-10-30-CR-1a-H.md)); with it off they're exported and stay 0, except `dht_peer_lookup_seconds_total` and `dht_peer_lookups_answered_total`, which always count. A hint is the BEP 51 responder that listed a hash new to us, kept for one direct `get_peers` before ordinary routing. No series has an infohash or endpoint label. Counts are per family leg, not per logical lookup.

| Series | Meaning |
|---|---|
| `dht_peer_lookup_seconds_total` | Run time of owned peer requests answered to a waiting caller, admission to answer. |
| `dht_peer_lookups_answered_total` | Those requests. The ratio of the two rates is the mean lookup duration. |
| `dht_hints_captured_total` | Responders kept as a hint (at most one per address family per hash, never refreshed). |
| `dht_hint_capture_rejected_total{reason}` | Responders not kept: `invalid` (port 0, unsupported encoding), `private` (private, reserved or blocklisted), `family` (no socket of its family), `full` (20,000 hashes already hold fresh hints). |
| `dht_hints_expired_total` | Hints that reached 60 s before any lookup asked for their hash, dropped unused. |
| `dht_hint_queries_total` | Hinted `get_peers` sent. |
| `dht_hint_fallbacks_total{reason}` | Hints a leg didn't use, going straight to ordinary routing: `expired` (age ≥ 60 s), `invalid`, `private`, `family` (the checks repeated at send), `throttled` (the per-IP guard, the request's RPC budget, the query rate or the outstanding cap), `guard_full` (20,000 restrictions, until the next tick prunes expired ones), `send_failed`. |
| `dht_hint_useful_total` | Hinted replies that carried peers. |
| `dht_hint_guard_skips_total` | Ordinary lookup queries not sent because their IP holds a retained hint restriction. |
| `dht_hints_held` | Gauge: hashes holding hints now. |
| `dht_hint_guard_entries` | Gauge: IPs with a retained restriction now (at most 20,000). |

`dht_hint_queries_total` + the sum of `dht_hint_fallbacks_total` = hints found at a leg's start. `dht_hint_useful_total` ≤ `dht_hint_queries_total`.

## Hint-first (CR-HINT-FIRST, 2026-11-21)

These series count only with `dht.hint_first` on ([the decision](decisions/2026-11-21-CR-HINT-FIRST.md)); with it off they're exported and stay 0. A hash new to us from a BEP 51 reply is marked for the fetch pool's T1 tier, one hash per responder, and its first lookup first asks that responder through CR-1a-H's checks and guard (whose series count those queries). No series has an infohash or endpoint label.

| Series | Meaning |
|---|---|
| `dht_hint_first_marked_total` | Sample hashes marked for T1: at most one per reply, and one outstanding per responder IP. |
| `dht_hint_first_skipped_total{reason}` | Replies' first new hashes not marked: `responder` (that IP has a T1 hint outstanding, or the per-IP guard restricts it), `full` (20,000 IPs hold outstanding T1 hints), `rejected` (the responder failed the public-endpoint checks, or its hint couldn't be kept). |
| `fetch_hint_keys_total` | New keys the pool took as hinted: a mark from the DHT's source with the switch on, on a public, non-interactive key. |
| `fetch_hint_ignored_total` | Hint marks the pool ignored: another source, the switch off, or a private or interactive key. |
| `fetch_hint_t1_waits_total` | Hinted keys that waited for their first lookup in T1. |
| `fetch_hint_t1_left_total{reason}` | Hinted keys that left T1 for their ordinary queue: `full` (the oldest, when 256 wait in T1 and a newer one arrives), `aged` (60 s in T1, when the DHT's hint has expired). |
| `fetch_hint_lookups_total` | Hinted keys' first lookups sent, from T1 or at once. |
| `fetch_hint_t1_waiting` | Gauge: T1 queue entries now, live or stale (at most 256 per queue). |

`fetch_admission_grants_total` gains `class="hinted"`: grants from T1 under coordinated admission (the same one permit per request as any class). `fetch_hint_lookups_total` ≤ `fetch_hint_keys_total`; a hinted key whose first lookup comes from another queue (it left T1) isn't counted there.

## Streaming peers (CR-1a-S, 2026-10-31)

These series count only with `dht.streaming_peers` on ([the decision](decisions/2026-10-31-CR-1a-S.md)); with it off they're exported and stay 0. A streaming lookup hands the pool its peers in batches of at most 8 as they arrive, with at most 2 queued and 1 held back per lookup, instead of one list at the end. No series has an infohash or endpoint label. Counts are per logical lookup (one session covers both address families), not unique hashes.

| Series | Meaning |
|---|---|
| `dht_peer_stream_batches_total` | Batches the DHT sent to streaming lookups. |
| `dht_peer_stream_backpressure_total` | Peers dropped at the moment the caller's batches were full: past the held-back batch, and any held back when the lookup ended. A peer dropped past the held-back batch isn't marked seen, so a later reply may offer it again, and it can be counted more than once. Not an error. |
| `dht_peer_stream_seen_full_total` | Peers ignored because the lookup had already seen 32 distinct ones. |
| `dht_peer_stream_terminals_total{kind}` | Streaming lookups the DHT ended: `complete`, `deadline` (the 25 s request deadline) or `cancelled` (the pool had let go). |
| `dht_peer_stream_first_batch_seconds_total` | Time from a streaming request's start to its first batch. |
| `dht_peer_stream_first_batches_total` | Streaming requests that sent a batch. The ratio of the two rates is the mean time to the first batch. |
| `fetch_stream_batches_total` | Batches the pool read. |
| `fetch_stream_peers_capped_total` | Streamed peers a key turned away because it already held its 32 peers. Apart from `dht_peer_stream_backpressure_total`. |
| `fetch_stream_terminals_total{kind}` | Lookup ends the pool saw: `complete`, `deadline`, `cancelled`, or `source_failed` (the finder went without an end, never counted as success). |
| `fetch_stream_first_fetch_seconds_total` | Time from a key's first streamed batch to its first fetch start. The clock starts only on a batch that added a peer to the key. |
| `fetch_stream_first_fetches_total` | Keys whose first fetch followed a streamed batch. The ratio of the two rates is the mean wait. |

`fetch_stream_batches_total` ≤ `dht_peer_stream_batches_total`: the pool doesn't read a batch queued for a lookup it has already let go of.

**"First fetch ms" isn't one measurement in both arms.** With `dht.streaming_peers` off, these series stay 0, so the CR-1a-S screen uses the mean lookup run time instead (`dht_peer_lookup_seconds_total` over `dht_peer_lookups_answered_total`), because peers arrive only when the lookup ends. That covers every answered lookup, including ones with no peers, and stops at the answer, not at a fetch. With it on, the screen adds the mean time to the first batch to the pool's mean wait from that batch to a fetch start, so it counts only requests that sent a batch and keys that then started a fetch. Compare the two arms only with that caveat: an off-to-on change is a rough guide, not a like-for-like speed-up.

## Lookup ledger (CR-LEDGER, 2026-11-20)

These series measure lookup cost directly, instead of deriving it from other counters ([the decision](decisions/2026-11-20-CR-LEDGER.md), `docs/build-plan.md` §0.5). They always count; no switch turns them on, and they change no packet, timer or decision. A **peer request** is one slot: an owned request (final or streaming), or a harvest-only one, with all of its address-family legs. It starts when it leaves the queue and runs (the same start as `dht_peer_lookup_seconds_total`), and it ends once. An admitted request waits in the queue for the next maintenance tick (up to 1 s, longer while lookups are parked for the bootstrap), holding its slot; that wait isn't residence. Queued requests that never start (`dht_peer_queued_dropped_total`) aren't in the ledger. Every label is a fixed set. No series has an infohash, endpoint, port or node-id label.

| Series | Type | Labels | Meaning |
|---|---|---|---|
| `dht_lookup_ended_total{reason}` | counter | `reason`: `values`, `no_values`, `deadline`, `query_cap`, `cancelled`, `shutdown`, `enough_values` | Peer requests that ended, one count each. Precedence: `cancelled` (the caller dropped its receiver), then `deadline` (the 25 s request deadline), then `enough_values` (CR-LOOKUP-END: the request held 8 distinct values, from replies of at least 2 sources, an IPv4 /24 or IPv6 /48 each; only with `dht.lookup_end` on), then `query_cap` (a leg spent the request's 64-query budget before its closest set had answered), then `values` or `no_values` (every leg converged on its closest set or ran out of candidates, with or without values). With `dht.lookup_end` on, a leg also converges once its 8 closest nodes that haven't failed have answered from at least 2 such sources, with no hint query out, without waiting for queries still out to farther nodes. `shutdown` means the request was still running when the actor stopped. |
| `dht_lookup_residence_seconds_total{reason}` | counter | as above | Slot residence of those requests, start to end, by the same reason. |
| `dht_queries_sent_total{purpose}` | counter | `purpose`: `peer_lookup`, `hint`, `scrape`, `bootstrap`, `refresh`, `explore`, `sample`, `ping` | DHT queries sent, by what they were for. `peer_lookup` is a peer request's ordinary routing `get_peers`. `hint` is a responder hint's direct `get_peers`. `scrape` is a BEP 33 lookup. `bootstrap` is the self-lookup, routers included. `refresh` is stale-bucket and join refresh `find_node`. `explore` is the sampler's exploration `find_node`. `sample` is `sample_infohashes`. `ping` covers table pings and querier verification. The actor never sends `announce_peer`. The purposes sum to `dht_queries_out_total`. |
| `dht_lookup_first_values_seconds` | histogram | `le`: 0.5, 1, 2, 4, 8, 12, 16, 20, 25, `+Inf` | Seconds from a request's start to its first reply with values, observed when the request ends. Only requests that got values are counted (`_count`). |
| `dht_lookup_without_values_total` | counter | — | Ended requests that never got a reply with values. |
| `dht_lookup_values` | histogram | `le`: 0, 1, 2, 4, 8, 16, 32, 64, `+Inf` | Distinct peer values each ended request found across its legs. At most 64, as many as a final reply holds. |
| `dht_hint_outcomes_total{outcome}` | counter | `outcome`: `values`, `no_values`, `unanswered`, `guard_skipped` | What each responder hint (CR-1a-H) came to. `values` and `no_values` mean the hinted `get_peers` was answered (an error reply counts as `no_values`). `unanswered` means it timed out, or its request ended first. `guard_skipped` means it wasn't sent because the per-IP guard refused it; that's also in `dht_hint_fallbacks_total` as `throttled` or `guard_full`. Stays 0 with `dht.responder_hints` off. |
| `dht_lookup_slots_occupied` | gauge | — | Occupied lookup slots: peer requests running now, each holding one slot. Never counts requests waiting in the queue (those are `dht_lookup_queued`). Set on each maintenance tick; equals `dht_peer_active`. |
| `dht_lookup_queued` | gauge | — | Admitted peer requests waiting in the queue to start, as of the last maintenance tick. Equals `dht_peer_queued`. Running plus queued stays within the slots (`dht_lookup_slots_capacity`). |
| `dht_lookup_slots_capacity` | gauge | — | The slots, set at start: 32, or with `dht.preset_slots` on the start intensity's count (32, 128 or 256 for Low, Balanced, Aggressive), fixed until a restart ([CR-1c](decisions/2026-11-21-CR-1c.md), [X-cr-balanced-rate](decisions/2026-12-27-X-cr-balanced-rate.md)). |

**Identities.** Over any window:
- the sum of `dht_lookup_ended_total` = `dht_lookup_first_values_seconds_count` + `dht_lookup_without_values_total` = `dht_lookup_values_count`;
- the sum of `dht_queries_sent_total` = `dht_queries_out_total`;
- `dht_hint_outcomes_total` for `values`, `no_values` and `unanswered` together = `dht_hint_queries_total`, once every hinted query has resolved.

**Reading CR-0's figures from the ledger.** Take rates over the same window, leaving `reason="shutdown"` out of every sum (it's recorded as the process stops, so it rarely reaches a scrape anyway), with `ended` = the sum of `rate(dht_lookup_ended_total)`:
- **`W`** (seconds a lookup runs) = the sum of `rate(dht_lookup_residence_seconds_total)` ÷ `ended`. A slot is held for `W` plus the queue wait (up to one tick; about none with `dht.lookup_end` on, which starts a request as it's admitted). Read it per `reason` too: a `W` held up by `deadline` and `query_cap` is a lookup that doesn't converge.
- **`q`** (queries per lookup) = `rate(dht_queries_sent_total{purpose=~"peer_lookup|hint"})` ÷ `ended`. A harvest-only request spends `peer_lookup` queries too, but none runs in production.
- **`y`** (stored per lookup) = `rate(metadata_new_verified_total)`, summed over origins, ÷ `ended`. Stored torrents from other sources count in the numerator too, so compare `y` only between arms with the same sources.
- **`L`** (running lookups, on average) = the sum of `rate(dht_lookup_residence_seconds_total)`, by Little's law, over windows much longer than the 25 s deadline (residence is counted when a request ends). It doesn't depend on when a tick lands, while `dht_lookup_slots_occupied` is sampled once a tick. Compare both with `dht_lookup_slots_capacity`.

`dht_peer_lookup_seconds_total` and `dht_peer_lookups_answered_total` are unchanged. They cover only requests answered to a waiting caller, so they're not the ledger's `ended`.

## Soft timeout (CR-SOFT-TIMEOUT, 2026-11-23)

With `dht.soft_timeout` on ([the decision](decisions/2026-11-23-CR-SOFT-TIMEOUT.md)), an owned peer request's `get_peers` to a candidate goes **soft** once it has been unanswered for 1 s, checked on the 1 s maintenance tick, so after 1–2 s. A soft query keeps its lane, so a leg never has more queries out than with the switch off (3), but it gives its place among the 8 closest up: the next candidate is asked once a lane frees, and the leg can end once 8 others have answered. A leg with fewer than 8 answers still waits for it. It stays out until it is answered or reaches the 4 s query timeout, and it counts against the outstanding cap the whole time, even after its request has ended. Both series are additive, always exported, and stay 0 with the switch off. No series has an infohash, endpoint or node-id label.

| Series | Type | Labels | Meaning |
|---|---|---|---|
| `dht_soft_timeouts_total` | counter | — | Lookup queries that went soft. Hint and router queries, scrapes and the node's own `find_node` lookups never do. |
| `dht_soft_timeout_late_replies_total` | counter | — | Of those, the ones that got any reply from the address asked (an answer or a KRPC error) after going soft and before the query timeout, whether their request was still running or not. Each counts once. A late reply settles its candidate as an ordinary reply would; a repeat is dropped. |

**Reading them.** `late ÷ soft`, over the same window, is the share of soft queries that would have answered within the query timeout: the live calibration signal for the 1 s value (CR-LEDGER has no time-to-answer series). A high share means legs often move past peers that would have answered; a low share means they move past mostly silent ones. The calibrated CR-SIM scenario, whose only replies past 1 s are its slow 3 s ones, gives about 0.13–0.15. `W` falling with the switch on (the ledger's `W` above) is the mechanism check. `late ≤ soft` always holds.

**Timeouts aren't like for like between arms.** With the switch off, a query still out when its request ends is dropped uncounted. With it on, a soft query outlives its request, and if it never answers it counts in `dht_timeouts_total` (and its node is marked failed). So the timeout rate reads higher with the switch on.

## Target prefixes (CR-1b, 2026-11-01)

With `dht.target_prefixes` on ([the decision](decisions/2026-11-01-CR-1b.md)), each BEP 51 `sample_infohashes` target and each exploration `find_node` target (the lookup the sampler starts when its frontier runs low) takes the next of 256 eight-bit prefixes, with a random suffix, from a cursor per address family and kind. A pass visits each prefix once, in bit-reversed order (0, 128, 64, 192, …). With it off, every target is drawn at random as before. A target steers which routing contacts come back, not which hashes are sampled. No series has an infohash, endpoint or prefix label.

| Series | Meaning |
|---|---|
| `dht_target_novel_nodes_total{kind}` | Contacts in replies that entered the sampler's frontier as new, by the kind of random target the query carried: `sample` or `explore`. Contacts from other replies (pings, peer lookups, refreshes) aren't counted. **Counts with the switch on or off**, so both arms of an A/B have it. |
| `dht_target_prefix_queries_total{kind}` | Uses of a prefix target that went out: each `sample_infohashes` sent (`sample`), and each exploration lookup that sent at least one `find_node` (`explore`, one per lookup, however many queries it sends). A cursor moves only when its query is sent, so throttling, the pause and the start hold don't skip a prefix. Stays 0 with the switch off and no shard. |
| `dht_sample_sent_total` | BEP 51 `sample_infohashes` queries sent. Always counts; exported with CR-1b so hashes can be attributed per call. |
| `dht_target_prefix_cycles_total` | Full passes of a cursor over its prefixes (all 256, or a shard's sub-range), summed over families and kinds. A pass isn't a claim that the keyspace was covered. Stays 0 with the switch off and no shard. |

**With a shard** (WK-4, set by `Assign` on a worker's DHT, WK-10c): a node whose shard is a sub-range of the prefixes uses the cursor whether the switch is on or off, since the cursor is how its walk stays in range. Its targets stay inside `start..end`, and a cycle is one pass over those `end − start` prefixes, so a narrow shard counts cycles faster than a whole-keyspace node at the same query rate. Compare cycles across nodes only with the same shard width. A new shard restarts the node, and its cursors start a new pass (cursors aren't saved). The full shard is no shard, and nothing changes.

`dht_target_prefix_queries_total{kind="sample"}` = `dht_sample_sent_total` with the switch on (or with a sub-range shard). Hashes are attributed to the sampling call, as before: new sample hashes per call is `dht_harvested_total{strategy="sample"}` over `dht_sample_sent_total`.

## uTP and address families (CR-4, 2026-11-02)

Two switches, read at start ([the decision](decisions/2026-11-02-CR-4.md)): `dht.utp`, on by default since [CR-COMB](decisions/2026-12-29-CR-COMB.md), and `dht.route_backoff`, off by default. With `dht.utp` on, metadata fetches try uTP first over a uTP socket that shares the DHT's port (6881), then fall back to TCP. With `dht.route_backoff` on, a fetch first asks the local routing table whether its address family has a route (a UDP `connect`, which sends nothing, cached per family for 2 s) and isn't dialled while it has none; a route that comes back is seen within 2 s. The same probe keeps `dht.utp` from trying uTP to a family with no route. The per-transport series are #51's and keep their names: `fetch_attempts_total`, `fetch_success_total` and `fetch_connect_timeouts_total{transport}`. No series has a peer, endpoint or infohash label.

| Series | Type | Meaning |
|---|---|---|
| `utp_retransmits_total`, `utp_connection_timeouts_total` | counter | #51's uTP socket counters: packets sent again, and connections dropped because the peer stopped answering. **Rendered only with `dht.utp` on.** A uTP connect refused by uTP's own connection table (full, or this IP's share full) sends nothing and isn't counted in `fetch_attempts_total{transport="utp"}`. |
| `fetch_family_attempts_total{family}`, `fetch_family_success_total{family}` | counter | The same attempts and successes as the transport series, by peer address family: `ipv4` (v4-mapped addresses included) or `ipv6`. A uTP try and its TCP fallback count twice, as in the transport series. Count with the switches on or off. |
| `fetch_no_route_total{family}` | counter | Peer TCP connects that failed as network unreachable (`ENETUNREACH`). Counted only: a remote router's ICMP for one prefix gives the same error, so it decides nothing. Counts with the switches on or off, and is the baseline gate for the route-backoff A/B. |
| `fetch_route_probe_down_total{family}` | counter | Local route probes that found no route (at most one per family per 2 s). Stays 0 unless `dht.route_backoff` or `dht.utp` is on. |
| `fetch_route_skipped_total{family}` | counter | Fetches not dialled because their family's last probe found no route. They fail as `unreachable` in `fetch_failures_total` without an attempt. Stays 0 with `dht.route_backoff` off. |
| `fetch_route_down{family}` | gauge | 1 while the family's last probe found no route. Stays 0 unless a switch probes. |
| `dht_utp_in_total` | counter | Datagrams on the DHT's port that the receive loop handed to uTP (after the blocklist check). Stays 0 with `dht.utp` off, when every datagram is handled as KRPC as before. With it on, uTP datagrams are not in `dht_packets_in_total`. A blocked uTP datagram is counted in `dht_denied_total` but not in `dht_packets_in_total`, unlike a blocked KRPC one, which is in both. Compare KRPC packet rates across A/B arms with `dht_packets_in_total`. |

The uTP share of fetches is `fetch_attempts_total{transport="utp"}` over the sum of both transports; uTP's success rate is `fetch_success_total{transport="utp"}` over `fetch_attempts_total{transport="utp"}`. A family with no DHT socket (an IPv4-only bind, for example) goes straight to TCP, so its peers add no uTP attempts.

## Crawler switches (X-dht-switch-identity, 2026-11-27)

One gauge says which crawler switches this process runs with ([the decision](decisions/2026-11-27-X-dht-switch-identity.md)). By default every one is on but `route_backoff` ([CR-COMB](decisions/2026-12-29-CR-COMB.md)). Each value is the switch's **effective** value: the compiled default, then `config.toml`'s `[dht]` key, then its `LODESTAR_DHT_*` variable, read from the same resolved config the DHT and the fetch pool are built from. It's set once at start and never changes while the process runs; none of these switches is in the Settings UI, so a change needs a restart. (Settings' `transport.utp` field is stored only, "not active yet": it doesn't drive `dht.utp`, and this gauge doesn't read it.) It's rendered by the serving process whether or not the DHT is enabled; with `dht.enabled = false` it still shows what the config resolved, but the DHT's switches then have nothing to act on. The intensity preset isn't in it: the settings can change it at runtime, so read it from the settings API.

| Series | Type | Meaning |
|---|---|---|
| `dht_switch{switch}` | gauge | 1 if the switch is on, 0 if off. Always all 13 series. `switch` is a fixed set from code, the `[dht]` key's name: `coordinated_admission`, `responder_hints`, `streaming_peers`, `target_prefixes`, `utp`, `lookup_end`, `preset_slots`, `hint_first`, `sampler_cooldown_split`, `sample_backoff_escalate`, `soft_timeout`, `route_backoff` (the 12 crawler switches), and `safe_restart` (CR-0d's restart proof). No other label. |

## Crawler gate (CR-gate-metrics, 2026-10-30)

The owner's gate (`docs/owner-decisions.md` §2.25) counts **unique infohashes whose info dictionary was fetched and hash-verified from the network in this run, then committed as stored and searchable**. See [the decision](decisions/2026-10-30-CR-gate-metrics.md). Everything is counted at a commit point (the writer's transaction, the prepare stage's and the pool's terminal loss of a key, the index's commit), never per fetch attempt.

**The gate's numerator is `searchable_new_total{origin="network"}`:** verified per minute is `rate(lodestar_searchable_new_total{origin="network"}[1m]) * 60`. `metadata_new_verified_total` is the stored stage of the same records, for diagnosing index lag; it isn't the gate.

| Series | Type | Meaning |
| --- | --- | --- |
| `metadata_new_verified_total{origin}` | counter | New rows the writer committed (`Inserted::New`), once per key. `origin` is `network` (the crawl's, the gate's numerator) or `recovery`: a start-time refetch of an incomplete import that stored a new row because the imported row was deleted (a filter relabel or retention) while the fetch was in flight, which is rare and never the crawl's (B-refetch-funnel). `import` is reserved and not rendered until it's counted. **Imports never reach it:** `lodestar import` writes through `Store::commit_import_batch` in its own process with the server stopped, not through the writer, and a network fetch of a stored import counts as `already_stored` (IMP-5). An import's own counts (new, merged, filtered) are its job's, shown on the `import_finished` annotation. |
| `searchable_new_total{origin}` | counter | Of those, records an index commit has reached (its watermark ≥ the row's id), once per key. A record can be counted one index commit late (see the decision). Stays 0 with search off. |
| `metadata_excluded_total{reason}` | counter | Outcomes that never count towards the gate, by `reason`. Once per key: `already_stored` (fetched and verified, but the store had it: refetched imports, have-filter misses; once per key except for the stale-lease race the decision describes), `filtered` (a drop rule, or the floor's hash list in prepare), `quarantined`, `invalid_metainfo` (hashed to the key but not usable metainfo), `failed_verification` (metadata that didn't hash to the key as its last fetch failure before the pool gave it up: the pool's terminal `Loss::Invalid` caused by `FailureKind::HashMismatch`, see [the decision](decisions/2026-10-30-CR-gate-hash-mismatch.md). A protocol or handshake violation as that last failure is the same `invalid` loss but isn't counted here, and a key whose last failure was anything else is only in `fetch_lost_total` under that reason), `store_failed` (its transaction failed), `source_stopped` (fetched, but every source that found it was disabled or purged by the time it was written, so it wasn't stored: a purge's fetches in flight, SRC-14b). Event counts, possibly several per key: `rediscovered` (each sighting of a stored torrent, not fetched) and `duplicate` (a result under a lease no longer current; the current holder's result is counted on its own). |
| `fetch_failures_total{kind}` | counter | Failed fetch attempts by kind: `unreachable`, `timed_out`, `refused`, `encryption_failed`, `invalid` (a handshake or protocol violation), `oversize`, `hash_mismatch` (metadata that didn't hash to the key; split out of `invalid` on 2026-10-30, [decision](decisions/2026-10-30-CR-gate-hash-mismatch.md)). `/api/status` `fetch.failures` has the same keys |
| `discovery_to_searchable_seconds` | histogram | Whole seconds from the key's first sighting in this run (the lease's discovery time; for a key restored from the fetch queue, this run's start) to the index commit that made it searchable. `origin="network"` records only. Buckets `le`: 1, 2, 5, 10, 30, 60, 120, 300, 600, 1800, 3600, 7200, `+Inf`. `_count` equals the `+Inf` bucket. |
| `discovery_to_searchable_dropped_total` | counter | Latency measurements lost to a full bound: the writer's 4,096-entry hand-off or the 65,536-entry wait queue (oldest evicted). The record still counts in `searchable_new_total`, without a latency, once an index commit passes the highest id dropped. |
| `discovery_to_searchable_backlog_seconds` | histogram | Of `discovery_to_searchable_seconds`, the samples that met the admission backlog regime (`fetch_admission_backlog`): discovered while it held, or a backlog began before the record became searchable, by the pool's transitions as they stand when the record is counted. A backlog's start is dated back to when its oldest waiter was queued, about 120 s before the pool notices it, so a record that became searchable in that window counts as clear. That moves at most one such window of records per backlog, and can move the clear p95 either way. Same buckets, sum and count rules. The **clear regime**, samples that never met a backlog, is the total less this, per bucket, in `_sum` and in `_count`. With remote workers it follows the coordinator's own pool only: a worker's backlog doesn't show ([X-latency-searchable](decisions/2026-12-15-X-latency-searchable.md)). |
| `discovery_to_searchable_backlog_dropped_total` | counter | Of `discovery_to_searchable_dropped_total`, those that had met the backlog regime when they were dropped, so the clear regime's dropped count is the total less this. |

Imports, recovery and every excluded reason are separate series, so a stricter filter moves `filtered` or `quarantined`, never the numerator. Rows a rule only hides, demotes or flags are stored and indexed, so they count (see the decision). Keys lost for other reasons (no peers, time-outs) are in `fetch_lost_total{reason}`. Like the other `/metrics` series, these are process-lifetime and carry no hash or endpoint labels.

## Storage and cache sizes (R-gauges, 2026-10-30)

Added for the v0.5.1 Linux soak, so a memory or disk ramp can be explained (owner's ruling on #189). See [the decision](decisions/2026-10-30-R-gauges.md). The file sizes are sampled every 60 s by a background task; a scrape reads the last sample and never touches the disk. The have-filter and hot columns already have `have_bytes` and `hot_columns_bytes`.

| Series | Type | Meaning |
| --- | --- | --- |
| `store_db_bytes` | gauge | Size of `lodestar.db`. |
| `store_wal_bytes` | gauge | Size of `lodestar.db-wal`; 0 when there is none. |
| `search_index_bytes` | gauge | Regular files under `data/index`: every index version and any rebuild in progress. 0 with search off. Symlinks aren't followed; the walk stops after 100,000 entries (an error). It includes each index's `titles/` folder: the title-suggestion set, about 87 B per title, and while a set builds, its sorted runs (each spelling's bytes plus 20 B) and the new set beside the old one. |
| `storage_sampled_seconds` | gauge | Unix time of the last sample that read all three sizes; 0 before the first. A stale value means samples are failing. |
| `storage_sample_errors_total` | counter | Sizes that couldn't be read, one per size per sample. Each keeps its last value. |
| `search_file_cache_entries`, `search_file_cache_bytes` | gauge | `file:(…)` id sets the serving index caches, and the bytes they retain as the 8 MiB budget charges them. |
| `search_browse_cache_entries`, `search_browse_cache_bytes` | gauge | Per-segment sorted tops the serving index caches (bounded at 4,096 entries), and their estimated bytes. |
| `search_result_cache_entries{kind}`, `search_result_cache_bytes{kind}` | gauge | The result cache by `kind` (`search`, `facets`): entries and estimated bytes. |
| `search_mmap_cache_entries{index}` | gauge | Live mappings each index's mmap cache kept at its latest prune, which runs after every commit: `index` is `main` (torrents) or `files`. It can't count the dead entries a prune drops, so judge it against the live segment files, not against flatness: it grows with legitimate segments. Absent with search off. [X-mmap-cache-prune](decisions/2026-11-03-X-mmap-cache-prune.md). |

The cache series render only with search on. There is no server-side detail cache: the detail caches are in the browser. SQLite's page cache isn't reported (see the decision).

## Memory attribution (X-mem-gauges, 2026-11-04)

Added so a soak's memory verdict can say which heap holds the memory. See [the decision](decisions/2026-11-04-X-mem-gauges.md). The storage sampler reads these every 60 s with the sizes above; a scrape reads the last sample. They come from the process that holds the corpus: the `--child` worker under the Unix supervisor, which serves `/metrics` itself, or the single process elsewhere. Each series is **absent** while it can't be read (before the first sample, on another OS, a field missing or odd), never 0.

Which heap C code (SQLite, zstd, ring) uses depends on the build:

- **musl builds** (the release builds: the Docker image and the tarballs): mimalloc is also the C library's `malloc`, through its `override` feature ([X-mimalloc-override](decisions/2026-11-05-X-mimalloc-override.md)). mimalloc's statistics then count C allocations too, and `mem_sqlite_bytes` is part of `mem_mimalloc_committed_bytes`, not beside it. `mem_rss_anon_bytes − mem_mimalloc_committed_bytes` approximates the rest.
- **Every other build** (Windows, and glibc builds from source): mimalloc is the Rust allocator only. C code allocates through the C library's `malloc`, which mimalloc doesn't count. SQLite counts its own heap, so `mem_rss_anon_bytes − mem_mimalloc_committed_bytes − mem_sqlite_bytes` approximates the rest: zstd, other C code and allocator overhead.

Either way the rest is neither an upper nor a lower bound. It also holds thread stacks and other anonymous mappings, and transparent huge pages that fill mimalloc's arenas past the slices mimalloc counts (read it with `mem_anon_huge_bytes`). mimalloc counts committed slices whether or not they're resident, which can make it too small.

**How soon freed memory goes back:** on Linux, mimalloc gives freed pages back to the system after 100 ms in `serve` and 10 ms in `lodestar worker`, not after its default of a second, so less of `mem_rss_anon_bytes` is memory that's already free. `MIMALLOC_PURGE_DELAY` in the environment (milliseconds) wins over Lodestar's value. After an update from inside the app, `serve`'s stays at a second until the image or package is updated too. See [X-serve-memory-return](decisions/2026-12-27-X-serve-memory-return.md).

| Series | Type | Meaning |
| --- | --- | --- |
| `mem_mimalloc_committed_bytes` | gauge | Bytes mimalloc has committed from the OS, from its own statistics (`commit_current`). Includes free space it hasn't returned. In musl builds (the release builds) it includes C allocations (SQLite, zstd) as well as Rust's; elsewhere Rust's only. |
| `mem_mimalloc_peak_committed_bytes` | gauge | The most `mem_mimalloc_committed_bytes` has been since start (`commit_peak`). |
| `mem_sqlite_bytes` | gauge | Bytes SQLite has allocated and not freed, process-wide, by its own count (`sqlite3_memory_used`). Every connection and its page cache is included. Part of `mem_mimalloc_committed_bytes` in musl builds (the release builds); outside mimalloc elsewhere. |
| `mem_sqlite_highwater_bytes` | gauge | The most `mem_sqlite_bytes` has been since start (`sqlite3_memory_highwater`, never reset). |
| `mem_rss_anon_bytes` | gauge | `RssAnon` from `/proc/self/status`: resident anonymous memory, every heap included. Linux only. |
| `mem_rss_file_bytes` | gauge | `RssFile` from `/proc/self/status`: resident file-backed pages, the memory-mapped index included. Linux only. |
| `mem_anon_huge_bytes` | gauge | `AnonHugePages` from `/proc/self/smaps_rollup`: anonymous memory in transparent huge pages, part of `mem_rss_anon_bytes`. Linux only. |
| `search_segments{index}` | gauge | Live segments in each index's current searcher, read at scrape: `index` is `main` (torrents) or `files`. Rendered with search on. |
| `mem_anon_mappings{size}` | gauge | Anonymous mappings outside the allocator's arenas, from `/proc/self/maps`, by the kernel's mapping size: `size` is `lt_128k`, `128k_512k`, `512k_2m` or `ge_2m`. A mapping counts when it has no path and inode 0 and isn't `---p` (a guard page or reserved space); a run of adjacent anonymous mappings spanning 256 MiB or more that holds one mapping of 64 MiB or more is an arena and doesn't count (a long run of small mappings still counts). Soak r4's C-heap growth showed as `128k_512k` ([X-soak-screen](decisions/2026-11-07-X-soak-screen.md)). Sampled with the gauges above; all four absent when the file can't be read whole. Linux only. |

## Fetch pool held and reserved bytes (X-fetch-pool-bytes, X-fetch-meta-reserve, 2026-11-06)

The fetch pool holds info dicts to a byte budget, `max_held_bytes` (64 MiB by default; see [the first decision](decisions/2026-11-06-X-fetch-pool-bytes.md) and [the second](decisions/2026-11-06-X-fetch-meta-reserve.md)). A fetch reserves room for its result once the peer has announced the dict's size and before it downloads any of it: the announced size, the client name, a full PEX list and the struct. While the budget is full the fetch waits. When it finishes, its reservation becomes the result's held bytes: the dict, PEX list and client name, plus the struct, until the consumer takes it from the output channel. Held plus reserved bytes stay within the budget, except for one dict larger than the whole budget, which is fetched alone.

| Series | Type | Meaning |
| --- | --- | --- |
| `fetch_held_bytes` | gauge | Bytes of finished fetches the pool holds: not yet joined, waiting for an output slot, or in the channel and not yet taken. |
| `fetch_reserved_bytes` | gauge | Bytes that fetches in flight have reserved for their results. Held plus reserved is what the budget limits. |
| `fetch_held_full_total` | counter | Times the budget (held plus reserved bytes), or a waiting reservation that holds dispatch (a whole dict's, a large dict's remainder, or a large dict's first window that only lacks room), stopped the pool starting fetches. It counts each time the pool becomes stopped, not each round it stays stopped. A result waiting for an output slot also stops fetching (outbox backpressure), but isn't counted here. |
| `fetch_reserve_timeouts_total` | counter | Fetches whose deadline ran out while they waited for a reservation. The first two for a key aren't counted as failed fetches, and the peer is tried again later; the third is charged as a `timed_out` failure, so a key can't wait out for ever. A steady rise means the budget is too small for the dicts being fetched. |
| `fetch_late_room_timeouts_total` | counter | Large-dict fetches that timed out after their room took half the fetch timeout or more in all (4 s at the default; the first window's wait and the growth's together), from a peer still sending at the deadline (one that fell behind its pace, or sent nothing for its last second, is charged as usual). The peer had too little time left, so the timeout isn't charged to it: the peer is tried again later, and the retry's growth goes ahead of growths without that credit. A key gets four of these, apart from the reservation waits above; the fifth is charged as a `timed_out` failure. A steady rise means large dicts are waiting too long for room. |

## Peers held by the pool's keys (X-fetch-peers-gauge, 2026-12-28)

`fetch_pending` stops at the queue's 200,000 keys, but each key keeps the peers found for it, up to 32, tried ones included. Their number can still grow in a full queue, and with it the pool's memory: an address takes 32 bytes, and a key's list has room for 4 at first and doubles when it's full, so a key with one address already takes 128 bytes. See [the decision](decisions/2026-12-28-X-fetch-peers-gauge.md).

| Series | Type | Meaning |
| --- | --- | --- |
| `fetch_pending_peers` | gauge | Peer addresses held by the keys queued or being fetched (`fetch_pending`), tried ones included. A peer that waits for a place at a busy address isn't counted: no key holds it yet. |

## First windows (X-fetch-first-window, 2026-11-14)

A fetch of a dict larger than one window (64 KiB, 4 pieces) must have that first window within 4 s of asking for it ([the decision](decisions/2026-11-14-X-fetch-first-window.md)). Past that the fetch ends as a timed-out failure of that peer; the key keeps its other peers.

| Series | Type | Meaning |
| --- | --- | --- |
| `fetch_first_window_timeouts_total{transport}` | counter | Fetches of a large dict whose first window didn't arrive within 4 s of being requested, by transport (`tcp`, `utp`). They're also counted among the `timed_out` failures. A steady share of honest fetches here would mean the bound is too tight. |

## Unreadable filter rows (F-filter-load-fail-closed, 2026-11-01)

See [the decision](decisions/2026-11-01-F-filter-load-fail-closed.md).

| Series | Type | Meaning |
| --- | --- | --- |
| `filter_rows_unreadable{kind}` | gauge | Stored filter rows the engine couldn't read at its last load, by `kind`: `rule`, `unless`, `class_rule`, `override`, `exception`, `allow`, `pack_override`. Enabled withholding rules, the `unless` of an enabled rule, Is adult classification rules and pack-rule overrides (the stronger action kept, the `unless` dropped; RP-2) fail closed; the rest are skipped, which only tightens. Every kind is rendered, 0 included. It drops back to 0 once the row is fixed or removed. The Insights exception `filter_rows_unreadable` names the rows. |

## Core re-judge stalled ranges (X-rejudge-stall, 2026-11-14)

See [the decision](decisions/2026-11-14-X-rejudge-stall.md). The core re-judge (§20.5) keeps the range of a batch whose stored torrents mostly wouldn't read, moves past it, and judges it again later; the pass stays unfinished while any range is left. Gauges as of the writer's last re-judge batch (0 before the first, and with no pass under way). Ids and counts only.

| Series | Type | Meaning |
| --- | --- | --- |
| `core_rejudge_stalled_ranges` / `core_rejudge_stalled_rows` | gauge | Ranges of stored torrents the core re-judge skipped because most of a batch wouldn't read, still to judge again, and the stored torrents they covered when they stopped (a range judged again in part loses those judged). Nothing in a range is changed until it reads, except that today's core's holds on the torrents in it that did read are written at once. A range is logged when it stops (`pipeline.core_rejudge_stalled`) and when it's judged through (`pipeline.core_rejudge_stall_cleared`). |

## Unverified backlog (X-sec-cr-sources-r3, 2026-12-05)

See [the decision](decisions/2026-12-05-X-sec-cr-sources-r3.md). BitTorrent keys found with claims but no metadata yet are kept to 500,000 per source and 2,000,000 in all, oldest first, and dropped 30 days after a source last reported them.

| Series | Type | Meaning |
| --- | --- | --- |
| `unverified_evicted_total{reason}` | counter | BitTorrent unverified items dropped, by `reason`: `cap_source` (past the source's cap), `cap_total` (past the total cap) or `aged` (no source reported it for 30 days). A dropped item may stay in an existing snapshot until that snapshot expires. A steadily climbing `cap_source` means one source finds far more keys than are ever fetched. |

## Source egress and kill switch (SRC-5, 2026-11-02)

See [the decision](decisions/2026-11-02-SRC-5.md). `PluginEgress::status()` gives these per running plugin, and `/metrics` renders them since SRC-14a ([decision](decisions/2026-11-02-SRC-14a.md)); a plugin that isn't running has no series. `route` is `direct`, `bind_address`, `interface` or `socks5`. `GET /sources` gives the same counts per source under `egress.live.counts`, with the down reason.

| Series | Type | Meaning |
| --- | --- | --- |
| `source_egress_up{plugin,route}` | gauge | 1 when the plugin's route is up (or direct), 0 when the kill switch is down or the route hasn't been checked yet. A down route also gives its reason in the Sources API. |
| `source_egress_requests_total{plugin,outcome}` | counter | Requests by outcome: `answered`, `kill_switch_refused` (refused before sending because the route was down), `kill_switch_aborted` (abandoned in flight when the route went down), `policy_refused` (SSRF guard or the plugin's host list), `transport_failed`. |
| `source_egress_trips_total{plugin}` | counter | Times the route went from up or unchecked to down. |

## Cluster port (WK-1, 2026-11-06)

See [the decision](decisions/2026-11-06-WK-1.md). Every series renders on every install, so a dashboard can tell "off" from "missing". With workers off (the default, `[cluster] enabled = false`) they're all 0. Counters are process-lifetime and summed over every time the port was opened, so turning workers off and on never sends them backwards. No series carries a worker name, address or certificate.

| Series | Type | Meaning |
| --- | --- | --- |
| `cluster_allowed` | gauge | 1 when workers are on (`[cluster] enabled`). |
| `cluster_listening` | gauge | 1 while the cluster port is bound and served. 0 with `cluster_allowed 1` means it couldn't open and is tried again (2 s, doubling to 5 minutes): see `cluster_start_failures_total` and the `cluster.start_failed` log line. |
| `cluster_start_failing` | gauge | 1 while workers are on but the port couldn't open and is being tried again; `GET /workers` says why in `start_failure`. |
| `cluster_workers_connected` | gauge | Remote workers with a live session. |
| `cluster_handshaking` | gauge | Connections still in their pre-authentication handshake (TLS, then the WebSocket upgrade or a join request). |
| `cluster_leases_held` | gauge | Leases remote workers hold now. `leases_outstanding` counts every lease, local and remote, plus keys waiting for a re-grant. |
| `cluster_leases_waiting` | gauge | Keys whose lease ended without an outcome (a worker went silent, was revoked or drained), waiting to be granted again. |
| `cluster_sessions_total` | counter | Worker sessions started. |
| `cluster_preauth_refused_total{reason}` | counter | Connections closed before authentication: `capacity` (over the pending caps, closed on accept), `handshake_timeout` (not finished within `handshake_timeout_secs`), `handshake_failed` (not TLS, no certificate this cluster's CA issued, a revoked or expired one, or a bad upgrade). |
| `cluster_join_requests_total` | counter | Join requests answered, granted or refused. |
| `cluster_granted_total` | counter | Keys granted to remote workers for the first time ("harvested" at grant, §19.3). |
| `cluster_regrants_total` | counter | Keys granted again after their lease ended without an outcome. |
| `cluster_busy_total` | counter | Claimed keys denied because grants were held back (§19.5 backpressure), or because the key's row in the saved fetch queue was being updated first ([X-sec-S6-26](decisions/2026-12-22-X-sec-S6-26.md)). |
| `cluster_claims_busy_total{cause}` | counter | Claimed keys denied as busy ("claim again later"), per key, by cause: `held_back` (grants held back, the same denials as `cluster_busy_total`: the writer's queue was full, §19.5, too many commits happened during the store check, or the key's row in the saved fetch queue was being updated first, about 0.1 s), `check_failed` (the batch's store check died or came back short, so the whole batch was denied, #607), `key_unknown` (the store couldn't read that key, #628) and `capped` (the worker already holds its lease cap, twice its assigned pool cap, so it claims again once it holds fewer: [X-lease-reconcile-every-session](decisions/2026-11-13-X-lease-reconcile-every-session.md)). A remote worker claims a busy key again with back-off, about a minute at most, then drops it and logs `worker.claims_gave_up` in its own log. Steady growth in the first three means the coordinator can't keep up: check its disk and load. Steady growth in `capped` means a worker sits at its cap: its pool is slow, or its leases aren't coming back ([X-wk-busy-metrics](decisions/2026-11-08-X-wk-busy-metrics.md)). |
| `cluster_claims_denied_excluded_total` | counter | Claimed keys denied as stored only because the store check excludes that key for the claiming worker, per key: the store found the key free or couldn't read it. A key a draining or paused worker claims is denied as draining and isn't counted. The worker drops the key; another worker or the built-in one may take it ([X-floor-renew](decisions/2026-11-14-X-floor-renew.md)). Normally 0 or close to it. |
| `cluster_handed_back_total` | counter | Keys a remote worker found larger than it fetches, or their torrents too large to read, too heavy to judge or too large to send there, that the built-in worker's fetch pool took, instead of their being counted as lost. Each key is handed back once, and each worker at most `HAND_BACK_ALLOWANCE` keys an hour. A key handed back before, one past the worker's allowance, one the pool has no room for and one the built-in worker refuses are counted as losses, not here. |
| `cluster_stale_reports_total` | counter | Worker reports with a stale fencing token, ignored. A `Fetched` report for a key committed (or lost as blocked) lately isn't counted: the worker sends it on `Accepted`, so the commit often comes first ([X-wk-fetched-lease-nits](decisions/2026-11-12-X-wk-fetched-lease-nits.md)). |
| `cluster_lease_reconcile_total{result}` | counter | What workers' reconcile lists did (WK-11b): after a spool replay with lease-count drift, a worker lists the leases it still holds. `returned`: leases on record for that worker, handed to it on an earlier session, that its list left out, given back for re-grant as after an expiry (no loss counted). `unknown`: listed leases not on record for it, mostly ones committed or ended while the list travelled; counted, never created. `refused`: lists refused whole (a paused or replaced worker, the built-in worker, parts out of order, or a second round within one heartbeat interval). Steady `returned` growth means workers keep losing grants across reconnects ([WK-11b](decisions/2026-11-12-WK-11b.md)). Kept in `FleetSnapshot` as `reconcile_returned`, `reconcile_unknown` and `reconcile_refused`. |
| `cluster_revoked_total` | counter | Sessions closed because their certificate was revoked or expired. |
| `cluster_protocol_errors_total` | counter | Sessions closed for a protocol error. |
| `cluster_version_refused_total` | counter | Workers refused for a protocol major version mismatch. |
| `cluster_skew_flags_total` | counter | Times a worker's clock was flagged as more than `max_skew_ms` off. |
| `cluster_pki_errors_total` | counter | Heartbeat ticks whose PKI reload or hourly upkeep failed; the previous state stays in force. |
| `cluster_start_failures_total` | counter | Times turning the port on failed (binding it or opening the PKI), each retry included. |
| `cluster_store_check_errors_total` | counter | Store reads that failed in the check before a grant, and checks that died or came back short. The check fails closed: a claim is denied (a short or failed check denies its whole batch as busy), and a re-grant leaves the key waiting for the next one (WK-10d). |

### The cluster tick (WK-10a, 2026-11-07)
Every second while the port is served, the coordinator plans the fleet and sends each remote worker its assignment, the workers' have-filter and the filter and dictionary snapshots. With no remote worker connected, nothing is built.

| Series | Type | Meaning |
|---|---|---|
| `cluster_have_rebuilds_total` | counter | Times the workers' have-filter was built or rebuilt from the store: once when the first remote worker connects, then each time it fills. |
| `cluster_have_rebuild_failures_total` | counter | Have-filter rebuilds whose store scan failed. The old filter stays, and the rebuild is tried again after a wait that doubles from 1 s to 5 minutes. |
| `cluster_have_filter_bytes` | gauge | Memory the workers' have-filter holds, two filters' worth during a rebuild. 0 until a remote worker connects. |
| `cluster_have_filter_at_cap` | gauge | 1 while the have-filter is at the largest size a worker accepts and full: workers claim more stored keys, which the coordinator answers itself. The `cluster.have_at_cap` log line says so once each time it turns on. |
| `cluster_snapshot_installs_total` | counter | Filter and dictionary snapshots built for remote workers: on a new filter engine, a new UTC day (the wire key) or a new dictionary. |
| `cluster_snapshot_install_failures_total` | counter | Snapshot builds or reads that failed; workers keep the snapshots they have. See the `cluster.snapshot_failed` log line, whose error names the cap passed. |
| `cluster_snapshot_acks_dropped_total` | counter | Snapshot acknowledgements dropped because that worker already had 16 waiting for the tick (an honest worker has at most 8). That transfer starts over after 60 s without progress. |
| `cluster_floor_reports_pending` | gauge | Remote workers' floor drops (`Lost` as `blocked`) not yet written as `worker-floor:<id>` tombstones. They're refused to every claim meanwhile. Normally 0: each is written within about a second (WK-10d). At most 100,000. |
| `cluster_floor_reports_total` | counter | Floor drops remote workers reported. |
| `cluster_floor_reports_written_total` | counter | Workers' floor drops written as tombstones (a key already tombstoned keeps its row and is counted too). A report the store skips isn't counted: one for a stored torrent, an item awaiting verification, or an import candidate. |
| `cluster_floor_report_write_failures_total` | counter | Writes of workers' floor drops the store refused. The reports are kept, still refused, and tried again after 5 s; the `cluster.floor_report_failed` log line says so once per streak. |
| `cluster_floor_reports_over_budget_total` | counter | Floor drops a worker reported past its budget (100 in a rolling hour). They're dropped: the worker is untrusted by then, and the floor still applies to whoever fetches the key next. The first one pauses the worker (a saved pause), takes its leases back and says so (`cluster.floor_reports_over_budget`). |
| `cluster_floor_reports_turned_away_total` | counter | Floor drops within a worker's budget reported while 100,000 were already pending (writes failing for a long time): counted, nothing else, and they use up no budget. |
| `cluster_floor_reports_lapsed_total` | counter | Floor drops refused because that same worker's earlier report of the key lapsed: nothing is held and no budget is used. Another worker's report of the key is taken as usual ([X-floor-renew](decisions/2026-11-14-X-floor-renew.md)). |
| `cluster_floor_lapsed_keys` | gauge | Keys whose worker floor report lapsed, remembered with their last workers so the store check can exclude them for those workers. At most 65,536; past that the oldest is forgotten. Kept in memory: 0 after a restart until reports lapse again. |
| `cluster_floor_lapsed_evicted_total` | counter | Lapsed keys forgotten because 65,536 were already remembered: the oldest goes first, and that key is then treated as it was before the store check could exclude it. Steady growth means many keys lapse in a short time. |

## Remote intake (WK-9, 2026-11-07)

See the decisions for [WK-9](decisions/2026-11-07-WK-9.md) and [WK-9b](decisions/2026-11-07-WK-9b.md). Remote workers' `Results` and `Counters` as the coordinator takes them, grant backpressure, and parked keys. Every series renders on every install; on a single machine they're all 0. No series carries a worker id, name or address, and every `outcome` value is from the fixed list below.

| Series | Type | Meaning |
| --- | --- | --- |
| `remote_records_total{outcome}` | counter | Records in remote workers' `Results` batches, by what became of them: `committed` (rebuilt and handed to the writer, which re-judges it; a resend read before the first copy's commit is handed over too, and stored once), `stale` (a token that isn't the sender's current lease; or a late result whose key is stored, in flight, or unknown to this run's fetch queue), `late` (a result from before a coordinator restart, committed under plan Q7; also in `committed`), `late_refused` (a result from a quarantined, revoked or purged worker, late or of this run ([WK-11](decisions/2026-11-11-WK-11.md)); one of this run still under its lease goes back to wait for a re-grant, with no loss counted), `purged` (leased before the worker's last purge, by the coordinator's own time), `refused` (its size, file count, piece length or piece count doesn't follow from its file list, its blob doesn't decode within its caps (bytes, depth, files, path bytes, components) or names an unknown dictionary, or a hybrid's other hash names another stored torrent: the lease ends as `invalid`), `clear` (a record sent in clear: every remote record is sealed (WK-8), so this is a misbehaving worker, a WK-13 signal; its lease ends as `invalid`), `unopened` (a sealed record that doesn't open: an unknown or expired wire key, a seal that fails under the session's worker id, or an inside that isn't its header's record; its lease ends as `invalid`, and nothing of it is logged) ([WK-9c](decisions/2026-11-07-WK-9c.md)). |
| `remote_undecodable_total` | counter | `Results` or `Counters` payloads that didn't decode. They're answered (so the worker drops them) and nothing in them is used. |
| `remote_backpressure_total` | counter | `Results` batches refused for now because the intake's queue in front of the writer was full; the worker sends them again later (§19.5). |
| `remote_hints_total{outcome}` | counter | Peer hints for a key the built-in worker holds, or that it found for a key a remote worker holds: `relayed` (in memory) or `dropped` (refused by the network policy: loopback, private, link-local, documentation and other special-use addresses). Hints are never stored (§18.7). The server's `cluster_` series count the remote-to-remote relay. |
| `remote_counters_total{outcome}` | counter | Counters in remote workers' `Counters` batches: `accepted` (added to the fleet's rollup row and to the worker's `BY_WORKER` row) or `refused` (a metric the coordinator counts itself, a dim or key outside its metric's domain, an hour outside the window, a new row over the fleet's daily cap, or a row at its cap). These two values only. |
| `remote_grants_held_back_total` | counter | Keys denied a new lease because the writer's queue was at or past its high-water mark (three quarters full) or the intake's queue was full (§19.5 backpressure), per key. `cluster_busy_total` counts these denials too, on the server's side. |
| `remote_parked_total` | counter | Keys waiting for a re-grant that went to the built-in worker because no cluster server was running (workers off), with their privacy kept. |
| `remote_parked_refused_total` | counter | Keys waiting for a re-grant that the built-in worker refused (tombstoned, quarantined or blocked by the filter): their leases ended as blocked, and they're never fetched. |

## Worker spool (WK-11, 2026-11-11)

See [the decision](decisions/2026-11-11-WK-11.md). A remote worker's on-disk spool (§19.6): what it fetched and processed while the coordinator couldn't be reached, kept until the coordinator accepts it. The coordinator sees only the first row, in each worker's heartbeat (`GET /workers`' `spool_bytes`). The rest are the worker's own counters (`lodestar_pipeline::spool::SpoolStats`, and the lease drift on `WorkerSpool`), process-lifetime, for the worker's own metrics when it serves them. No series carries a key, a name, a peer address or a byte of a record.

| Series | Type | Meaning |
| --- | --- | --- |
| `spool_bytes` (heartbeat stat) | gauge | Bytes the worker's spool holds on disk now: segment headers and sealed records. At most 1 GB (the cap); 0 with nothing spooled, or no spool. |
| `worker_spool_records` | gauge | Records (one `Results` or `Counters` batch each) spooled and not yet removed. |
| `worker_spool_appended_total` | counter | Records written to the spool. |
| `worker_spool_full_total` | counter | Batches the spool refused because they would pass the byte cap. They stay in memory and go out on the next session. |
| `worker_spool_paused` | gauge | 1 while the spool is full: fetching and claims are paused and the DHT keeps only its routing, until a replay brings it back under half the cap. |
| `worker_spool_dropped_total{reason}` | counter | What was dropped when read back, never replayed: `old` (records whose batch was made more than 24 h ago, the age cap, or stamped more than 60 s ahead of the clock; a segment dropped whole by its age counts all its frames, which can include ones already counted as torn or damaged), `torn` (torn tails: a final write cut short by a crash, once per segment), `damaged` (damage events, not records: a bad frame with more after it, which ends its segment without counting the frames after it; a record that doesn't open or decode; a segment of another worker or with an unreadable header). |
| `worker_spool_segments_removed_total` | counter | Segments removed, overwritten with zeros first: every record accepted, wholly past the age cap, or dropped as damaged. |
| `worker_spool_leftovers_total` | counter | Leftover or foreign files that couldn't be removed when the spool opened (another program held them). They're skipped, and the next start tries again. |
| `worker_spool_sync_failures_total` | counter | Syncs that failed, wherever they happened. Each closes its segment, so nothing more is appended to it. A failed sync at the end of a round of writes is in `worker_spool_errors_total` too; one inside an append isn't, because that append itself succeeded. |
| `worker_spool_errors_total` | counter | Spool writes, reads and removals that failed (the disk, not the format), and a spool that wouldn't open. A batch that couldn't be written stays in memory; a segment that couldn't be read or removed is set aside until the next start. |
| `worker_spool_unavailable` | gauge | 1 when the spool couldn't be opened at start: the worker runs without one, keeping unaccepted batches in memory. |
| `worker_spool_lease_drift_total` | counter | After a replay drains, the difference between the leases the worker holds and the coordinator's count for it (`HeartbeatAck.leases`), summed each time they differ. |
| `worker_spool_lease_reconcile_total{result}` | counter | The coordinator's answers to this worker's reconcile lists, sent when `worker_spool_lease_drift_total` grows: `returned` (leases it gave back for re-grant), `unknown` (listed leases it had no record of) and `refused` (lists refused whole). A coordinator older than protocol 1.1 is sent no list ([WK-11b](decisions/2026-11-12-WK-11b.md)). Kept in the spool's counters, like `worker_spool_lease_drift_total`, until the worker has a metrics export. |

## Crawl interface (X-vpn-bind, 2026-11-28)

Only when `dht.interface` names an interface; absent otherwise. `docs/decisions/2026-11-28-X-vpn-bind.md`.

| Series | Type | Meaning |
|---|---|---|
| `crawl_interface_up` | gauge | 1 while the interface the crawl is limited to is usable, 0 while it's missing or down ("VPN down": the crawl is paused and no socket uses another route) |
| `crawl_interface_trips_total` | counter | Times it went from usable to down, by a check or by a pinned socket's send failing as if it were gone |

## Torrents stored (X-healthz-count-async, 2026-11-28)

The start no longer counts the store. The fill thread counts it in a read snapshot taken before the writer started, then fills the have-filter. `docs/decisions/2026-11-28-X-healthz-count-async.md`.

| Series | Type | Meaning |
|---|---|---|
| `torrents` | gauge | Torrents stored: the count at start plus what the writer has stored since, as `stats.stored_torrents`. **Absent** until the start-up count lands (seconds after a start on a large store), never 0 or a partial count, so a dashboard shows a gap, not a drop. Absent for the rest of the run if the store couldn't be counted in the start's snapshot (`pipeline.have_fill_failed` with `stage` `count` says why; that count isn't tried again, while a failed `scan` is, and crawling waits for it). |
| `have_capacity`, `have_bytes`, `have_entries` | gauge | While the start-up count runs they read the have-filter's one-word placeholder (capacity 1, 8 bytes, and the hashes the writer has inserted since the start). Once the filter is sized from the count, before the fill's scan, `have_capacity` and `have_bytes` jump to the real filter's; `have_entries` then climbs as the scan fills it. |

## Verify feeder (X-import-verify-refetch, 2026-12-18)

Imports whose metadata isn't verified, and partial file lists, get their info dicts fetched, so a verified dict upgrades them. The verify feeder queues them three ways: imports somebody signed in has just opened (at most once a day each, and only while scraping is on), then rows the crawler sees again, then a walk over every row by id, resting 30 days after each pass. The walk keeps one in four of those in flight whenever it has rows left. Each key gets one peer lookup, and wanted keys share the lookups that can run at once, which are the DHT's lookup slots (`dht_lookup_slots_capacity`: 32, or the intensity preset's count with `dht.preset_slots` on): an eighth always (at least one), up to a quarter while no crawl key waits. `docs/decisions/2026-12-18-X-import-verify-refetch.md`, `docs/decisions/2026-12-25-X-verify-feed-share.md`. With no enabled peer finder the feeder doesn't run, and every series reads 0.

| Series | Type | Meaning |
|---|---|---|
| `verify_feed_queued_total{via}` | counter | Imports queued for their info dict: `opened` (somebody opened it; one dropped because 256 already wait isn't counted), `sighting` (the crawler saw the hash again: a live swarm), `sweep` (the walk). |
| `verify_feed_upgraded_total` | counter | Queued imports whose fetch ended with the row reading verified. A row deleted, held or made private meanwhile counts as neither upgraded nor lost. |
| `verify_feed_lost_total{reason}` | counter | `no_metadata`: queued imports whose fetch ended with the row still wanted (no peers in the one lookup, no dict, or a dict that wasn't the import's). `queue_full`: sightings dropped because 100,000 were already waiting to be checked. The feeder takes at most 10,000 sightings off the wait a tick and examines them only until it has room for no more, so a busy feeder leaves the rest waiting, and a full wait drops them here. |
| `verify_feed_in_flight` | gauge | Imports queued and not yet fetched or lost: at most twice the wanted keys' lookup ceiling. |
| `verify_feed_cursor` | gauge | The last torrent id the walk has read this pass; 0 when a new pass starts. With `verify_feed_max_id`, the pass's progress. |
| `verify_feed_max_id` | gauge | The highest torrent id when the walk last read. |
| `fetch_wanted_lookups` | gauge | Peer lookups in flight for wanted keys: never above the ceiling (a quarter of the DHT's lookup slots, `dht_lookup_slots_capacity`). While wanted keys wait, the floor (an eighth) is reached as slots free up; a crawl that held every slot first keeps it until those lookups end. With `dht.coordinated_admission` off it also counts a lookup for the moment before a full DHT refuses it. |
| `fetch_wanted_lost_total` | counter | Wanted keys the fetch pool gave up on: their one lookup found no peers, or none served the dict. `verify_feed_lost_total{reason="no_metadata"}` counts these from the store's side once each lease ends, along with any other fetch that ended without upgrading its row. |

## Reindex log (X-index-watermark-guard, 2026-12-18)

`reindex_log` is pruned behind the indexes that read it ([X-reindex-log-prune](decisions/2026-12-18-X-reindex-log-prune.md)). These show its size and what holds its floor, so a floor that stops moving shows: `reindex_log_entries` climbs while `reindex_log_floor` stays flat, and `reindex_log_pin` names the holder. The live indexer reads them after each prune batch, with lookups whose cost doesn't grow with the log. All are **absent** with search off and until that first read. They're read on the indexer's idle polls, so while a resync or a population backfill keeps it busy they keep their last values, or stay absent if there's none yet. `docs/decisions/2026-12-18-X-index-watermark-guard.md`.

| Series | Type | Meaning |
|---|---|---|
| `reindex_log_head` | gauge | The newest entry ever issued. It never goes back. |
| `reindex_log_entries` | gauge | Entries not yet pruned: the head minus the highest seq pruned. An upper bound: after the STORE-03 repair raised the head past entries that were never written, it counts them too until the prune passes them. |
| `reindex_log_oldest` | gauge | The oldest entry left: one above the highest seq pruned. Absent while the log is empty. |
| `reindex_log_floor` | gauge | The highest seq the prune may take: the lowest pin. Absent while the live index has recorded nothing. |
| `reindex_log_pin{by}` | gauge | The seq each holder keeps the floor at or below: `live` (the live index's committed watermark), `rebuild` (a blue/green build's), `percolator` (one below the oldest entry its queue of kept promotions still names) and `aside` (the lowest seq a filter change that puts stored torrents aside holds while it searches and commits, [X-sig-change-aside](decisions/2026-12-19-X-sig-change-aside.md)). A holder with nothing pinned has no series. |

The indexer's replay of the log ([X-reindex-dedupe](decisions/2026-12-18-X-reindex-dedupe.md)):

| Series | Type | Meaning |
|---|---|---|
| `search_indexed_total` | counter | Torrents the indexer added, plus reindex log entries it replayed and torrents a population backfill re-read, counted at commit. Since X-reindex-dedupe it leaves out entries the indexer skipped: an entry for a torrent the same catch-up step added from its row after the entry was logged, or one a later entry for the same torrent in that step supersedes. A replayed entry can still write nothing: a torrent the index hasn't reached yet, or a deletion. |

## Notification delivery (X-notify-dispatch, 2026-12-18)

Alerts, update news and health sent to ntfy, Discord, email and signed webhooks, and the digest to ntfy, Discord and email ([part 1](decisions/2026-12-18-X-notify-dispatch.md), [part 2](decisions/2026-12-19-X-notify-dispatch-b.md), [part 3](decisions/2026-12-19-X-notify-dispatch-c.md)). A digest counts once per channel like any other notification. Each delivery is recorded before it's sent, so a stop or crash sends it at most once more. Counted since the start; **absent** until the dispatcher is set up. Counts only: never a search, a name or an address. The Serve KPIs (§6.7) stay null for now.

| Series | Type | Meaning |
|---|---|---|
| `notify_delivered_total{channel}` | counter | Notifications a channel accepted, after any retries, by `channel`: `ntfy`, `discord`, `email`, `webhook` (a webhook is routed only once it has a signing secret, X-notify-dispatch-b). Every channel is rendered, 0 included. |
| `notify_failed_total{channel}` | counter | Notifications a channel didn't accept after their retries (4 attempts). They aren't tried again later. |
| `notify_retries_total` | counter | Send attempts beyond each notification's first, delivered or not. |
| `notify_dropped_total` | counter | Update events dropped because the dispatcher's inbox (64) was full. The update itself goes on. |
| `notify_empty_total` | counter | Notifications not sent because none of their results was shown any more when built (removed, hidden, or not yet served), or their channel was taken off the route after they were claimed. |
| `notify_stale_total` | counter | Notifications given up: their send had begun twice already, they were left pending more than a day, or the store couldn't build them 3 times in a row. |
| `notify_unset_total` | counter | Notifications given up because their channel was no longer set up when sent. |
