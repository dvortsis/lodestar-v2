# Benchmarks and quality gates

`lodestar-bench` holds the synthetic dataset generator and the bins CI
gates on (architecture §3, §8, §17). Run each in release:

| Bin | What it checks | CI job |
|---|---|---|
| `size-report` | Bytes per torrent against the §3 size budget | `size budget (§3)` |
| `search-bench` | Search latency p95 per query class, count estimates; at 200k also each class against its CI baseline ([200k baseline](#the-200k-baseline)) | `search latency (§3)`, in `ci-ok` |
| `relevance` | Ranking quality: NDCG@10, MRR, recall@50 | `relevance (§8)` |
| `size-report --dataset` | Every §3 size figure at 10M, with a JSON report ([10M mode](#10m-mode)) | `bench-10m.yml`, weekly on the benchmark machine |
| `search-bench --dataset` | Every §3 latency row at 10M, steady-state RSS, new torrent → searchable under ingest, cold start, with a JSON report | `bench-10m.yml`, weekly on the benchmark machine |
| `ingest-bench` | Coordinator ingest and grant p95 together, with four workers over mutual TLS, and the record size on the wire, with a JSON report. Not the 10M case. The worker's memory is `crates/lodestar/tests/worker_rss.rs`'s | `bench-10m.yml` runs `--gate` on the benchmark machine; the workspace tests run `--smoke`, and `--gate --plant-stall`, which has to fail |
| `reporting-overhead` (an example: it needs the API crate, a dev-dependency) | Insights' cost: search p95 and ingest with Insights open and the digest running, rollup bytes per year | `reporting overhead (§3)`, nightly |
| `cold-start` (an example) | Time from a start to the first `/healthz` (`Pipeline::start`) and until crawling starts (the have-filter filled), on a synthetic store of N torrents; since X-healthz-count-async also until the start-up count lands (`counted_ms`) and how far the WAL grows while the fill holds its read snapshot under a side writer (`wal_peak_bytes`). `cargo run --release -p lodestar-bench --example cold-start -- [TORRENTS] [DIR]` (X-healthz-cold-start) | none (reported) |
| `mem-titles` (an example) | The title-suggestion build's peak memory doesn't grow with the store: peak `Anonymous` at 2N within 8 MiB of N (X-import-drain-memory) | `soak screen (release candidates)` (`soak-screen.yml`: release branches and by hand), as shipped (musl) |

## 10M mode

The §3 budgets are set "on a synthetic 10M-torrent / 300M-file dataset, 4
cores, NVMe". `--dataset DIR` runs `size-report` and `search-bench` there.
It can't run in a pull request's CI (M8-PERF-3 adds the dedicated runner's
workflow). The CI gates above don't change: without `--dataset` both bins
run the CI gates' tables.

```sh
# Builds the dataset once (hours at 10M; about 25 GB), then measures it.
# Run search-bench in a fresh process: cold start and steady-state RSS
# aren't measured in the process that built the dataset.
cargo run --release -p lodestar-bench --bin size-report -- \
    --dataset /bench/10m --torrents 10000000 --json size.json
cargo run --release -p lodestar-bench --bin size-report -- \
    --dataset /bench/10m --torrents 10000000 --json size-low.json --low-resource
# Root is needed only to drop the page cache. With --drop-caches the
# dataset must already exist (built above, without root): it never builds.
sudo target/release/search-bench \
    --dataset /bench/10m --torrents 10000000 --json search.json --drop-caches
target/release/search-bench \
    --dataset /bench/10m --torrents 10000000 --json search-low.json --low-resource
```

`search-bench` allocates as `serve` does (X-bench-10m-honest): mimalloc,
with freed memory given back after 100 ms and no huge pages. mimalloc reads
those two settings before `main`, so on Linux the bench starts itself again
once with them; a `MIMALLOC_PURGE_DELAY` of your own wins. A glibc build's
SQLite and zstd still use glibc's `malloc`, as a glibc `lodestar` does. The
released images are musl builds, where mimalloc serves those too.

### The dataset

`lodestar_bench::dataset` builds it once into the folder you name and
reuses it after that:

- **Keyed** by the dataset format (`dataset::FORMAT`), the generator's
  version (`synth::VERSION`), the seed and the torrent count, recorded in
  `dataset.json`. A folder whose key differs is refused, and the message
  names both keys. Raise `synth::VERSION` in any change to what a seed
  generates, and `FORMAT` in any change to how a dataset is built.
  A dataset built with another store schema is refused too: it's never
  migrated in place.
- **Never a data directory.** It builds only in a new or empty folder, or
  one holding a `dataset.json`, and refuses `$LODESTAR_DATA_DIR` and any
  folder under it.
- **Built like a real store:** 20,000 torrents, a trained zstd
  dictionary, the rest with it; enrichment; one scrape a torrent from 20
  synthetic trackers; a year of Insights rollups (B11a's wide hour, every
  metric) compacted at the anchor; then both indexes. An interrupted build
  resumes from its last finished phase. A newer search schema or tokenizer
  names a new index folder, so the stored corpus is indexed again and the
  old index folder is removed; every
  open checks that the index holds the whole corpus. `search-bench
  --built-only` does none of this: it fails unless the dataset is finished
  and has an index in the build's format.
- **Deterministic:** nothing reads the clock, so two clean builds of one
  key give the same SQLite file byte for byte, except two header counters
  SQLite bumps at each checkpoint (`bench/tests/dataset.rs`).
  Tantivy names its segments at random, so the indexes match by their
  documents, not their bytes.
- **Read-only once built.** Measurements that write (steady-state RSS
  and new torrent → searchable, which store torrents) run on `DIR/scratch`, a copy `dataset::scratch`
  makes and `dataset::drop_scratch` removes. Leave room for it: as much
  again as the dataset.

### What size-report adds

`size-report --dataset` measures the dataset's files instead of a
temporary corpus: the four CI figures, store plus torrent index
(≤ 1,536 B), the all-in figure (store and both indexes, about 2.3 KB,
reported, never gated), and a row for each index field that isn't
populated, which keeps the verdict `incomplete` until every 1.0 field has
a producer. `--low-resource` drops the file index's budget (`off`) and
reports the switches this build lacks for that mode as `unavailable`.

### What search-bench adds

`search-bench --dataset` runs every table the CI gate runs (keyword,
browse, regex, `/search`'s lease and count estimates, collapse, zero-result
recovery, broad file clauses, facets, suggest) on the dataset, with swarm
data loaded from the store as the server loads it, and each p95 becomes a
row against its limit. `--no-hot` and `--only` are refused with it, so
no row is left out. **Every query is a request of its own,** with its own
token and the server's budget. One its budget cut short is counted, and its
time counts as at least that budget. Then:

| Row | How |
|---|---|
| Cold start (`cold_start.*`) | First, before anything else opens the dataset: open the store and index, load the hot columns from SQLite, answer the UI's first page with its rows. Reported (§3 sets no number). `--drop-caches` (root, needed only for this) drops the OS page cache first and opens only an existing dataset, never building one; the row id says whether it did (`page-cache-dropped` or `page-cache-as-found`). `unmeasured` when this process built the dataset. |
| Insights (`insights.*`) | The overview's and the stage pages' store reads for the UI's ranges (24h, 7d, 30d, all: the year of rollups), uncached, as a range's first open makes them. Gated at 50 ms. |
| Steady-state RSS (`rss.steady.*`) | On the scratch copy, as a server holds memory: hot columns, the title set, and a live indexer at its production settings following a trickle ingest (4 a second). One pass of a mixed keyword, browse and facet load warms it, then it runs for `--steady-secs` (60), sampled every 250 ms. The highest `RssAnon` + `RssShmem` of any sample (`rss.steady.own-and-shared`), what the system can't take back, is gated: < 1 GB, or < 512 MB with `--low-resource` (decimal). The limit counts Lodestar's own memory only (`docs/owner-decisions.md` §2.146). The highest `VmRSS` sample (`rss.steady.max`), mapped files included, is reported. `RSS_HELD` in `search-bench.rs` names the row that is held. What the highest and the median sample consist of is reported, not gated: `rss.steady.{max,median}.own` (`RssAnon`, the process's own memory), `.shared` (`RssShmem`) and `.files` (`RssFile`, mapped files) add up to it, and `.files.{store,torrent-index,file-index,rest}` split the last by file, from `/proc/self/smaps`. `rss.steady.anon` is the highest `RssAnon` of any sample. `unmeasured` when this process built the dataset. |
| New torrent → searchable (`nrt.*`) | The CI's idle check (`nrt.idle.max`), then `--nrt-rounds` (50) probe torrents stored among a background ingest of `--ingest-rate` (100 a second), each timed from its insert until a hash lookup finds it. The slowest is gated at 5 s; the p95 and the rate reached are reported. If the ingest reached less than 90% of the rate asked, the latency rows are `unmeasured`. |

`--low-resource` runs the plan's RQ8 subset: no file-clause or regex rows
(`off`) and the 512 MB memory budget, counted the same way. This build has no switch to turn the
trigram field, the file index or the caches down, so those rows are
`unavailable` and the verdict stays `incomplete` until it does.

### The limits

| Row | p95 limit | Whose | Wanted, not gated |
|---|---:|---|---:|
| Keyword classes, `/search` included | 30 ms | §3 | |
| Word + file clause | 150 ms | §3, file-level | 30 ms |
| Broad file clause, cold and warm | 150 ms | §3, file-level | |
| Browse, cached | 50 ms | §3 | |
| By seeders and by trackers, cold | 75 ms | runner | 50 ms |
| Regex | 500 ms | §3 | |
| Zero-result recovery | 30 ms | runner | |
| Facets | 100 ms | §3 | |
| Suggest | 15 ms | §3 | |
| Insights reads | 50 ms | §3 | |

The runner's are guards against regressions, for rows §3 has no figure for.
The recovery pass stops at a deadline of 20 ms, so its row can pass with
every pass cut short: read its note. The count estimate's tolerance is the
runner's too. The table and the
report say whose each limit is.
`docs/decisions/2026-12-28-X-bench-10m-honest.md` has the reasons.

### The JSON report

`--json PATH` writes one object:

| Field | What |
|---|---|
| `report_format` | 1. Raised when a field changes meaning. |
| `tool`, `mode` | `size-report` or `search-bench`; `default` or `low-resource`. |
| `verdict` | `fail` if a row failed; else `incomplete` if one is `unavailable` or `unmeasured`; else `pass`. |
| `machine` | `cores`, `memory_bytes`, `cpu`, `os`, `arch`, `kernel`, and `disk` (`nvme`, `ssd`, `hdd` or `unknown`) for the dataset's folder. Anything unreadable is `null`. |
| `dataset` | The key: `format`, `generator`, `seed`, `torrents` (`null` without `--dataset`). |
| `git` | `rev` (`$GITHUB_SHA`, else `git rev-parse HEAD`) and `dirty`. |
| `rows` | Each `{id, budget_row, value, unit, budget, limit_from, wanted, note, status, reason}`. |

A row passes when `value <= budget`. `limit_from` says whose the budget is:
`§3`, `runner` (a guard, above), `plan RQ8`, or `null` where the tool
doesn't say (`size-report`, `ingest-bench`). `wanted` is a tighter figure to
compare with, never gated. `note` says what else to know of the figure: how
many queries were cut short. `status` is one of `pass`, `fail`,
`reported` (no budget in §3), `off` (not offered in this mode, or measured by another tool),
`unavailable` (the build can't do it yet) or `unmeasured` (the value can't
be trusted);
the last three carry a `reason`. With `--gate`, a `--dataset` run exits 1
unless the verdict is `pass`. Row ids are stable; M8-PERF-3 gates on them.

## The 200k baseline

CI runs `search-bench` at 200k torrents, where every class runs 10 to 50
times under its §3 threshold (those are set for 10M). So it also holds each
class to `bench/search/baseline-200k.txt` (TEST-06, X-crfix-ci-tests):

```sh
cargo run --release -p lodestar-bench --bin search-bench -- --torrents 200000 --gate --baseline bench/search/baseline-200k.txt   # as CI runs it
```

- **The rule** (`bench/src/latency_baseline.rs`): a row fails when its p95
  is more than **4×** its baseline **and** more than **1 ms** above it. The
  ratio covers CI's shared runners: one class's p95 spread up to 2.46×
  between the fastest and slowest of 8 runs on `main`. The floor keeps
  sub-millisecond classes from failing on a few hundred microseconds of
  noise. A 5× slowdown in keyword search (1.3 ms → 6.5 ms) fails.
- **What's compared:** the first table's classes (`search.<class>.p95`),
  the file-set classes, and the `/search` API's first pages
  (`search.api.<class>.p95`). A baseline row the run didn't measure fails
  too, so renaming or dropping a class needs a new baseline; a new class is
  reported until it has one. `--only` and `--no-hot` skip that check.
- **The figures are CI's,** not a laptop's: each row's median p95 over the
  last 8 green `search latency (§3)` runs on `main`, read from their logs.
  To refresh them (after a change that makes search faster or slower on
  purpose, or a runner change), fetch those jobs' logs through the API and
  run the script over them:

  ```sh
  gh api "repos/<owner>/<repo>/actions/workflows/ci.yml/runs?branch=main&per_page=40" --jq '.workflow_runs[].id'
  gh api "repos/<owner>/<repo>/actions/runs/<run>/jobs?per_page=100" \
    --jq '.jobs[] | select(.name == "search latency (§3)" and .conclusion == "success") | .id'
  gh api "repos/<owner>/<repo>/actions/jobs/<job>/logs" > log-<job>.txt   # one per job, 8 in all
  python3 -I bench/search/baseline-from-logs.py log-*.txt > bench/search/baseline-200k.txt
  ```

  Commit the new file with a decision record that says why it moved.

## Reporting overhead

```sh
cargo run --release -p lodestar-bench --example reporting-overhead -- --gate   # as the nightly runs it
```

About 17 minutes: a 100,000-torrent corpus with a year of rollups, then
six base/loaded pairs of 30 s search phases and six of 10,000-torrent
ingest phases. The load is an open Insights tab at the UI's rate (the
overview and the Fetch page refetched every 30 s) plus a digest preview
each round. The operative gate is a round's share of the 30 s period (at most 1%); the timed deltas are mostly run-to-run noise at that rate and gate only gross regressions. The gates, the noise allowance and the measured numbers are
in `docs/decisions/2026-11-01-G-m5a.md`. It is too long for a pull
request's CI, so it runs nightly and is a local gate for changes to
Insights, the digest or the store reader.

## Relevance

```sh
cargo run --release -p lodestar-bench --bin relevance            # report
cargo run --release -p lodestar-bench --bin relevance -- --gate  # as CI runs it
cargo run --release -p lodestar-bench --bin relevance -- --all   # every query
```

The suite builds a store and index from a fixed corpus the way the
server does (insert, swarm scrape, enrichment, indexing), runs each
judged query through the path `/search` takes (a searcher lease and its
first page of 50, with filter-hidden torrents and Adult left out), and
scores the results. It takes a few seconds and reads nothing from the
network or the clock, so two runs print the same thing.

### The files

`bench/relevance/` holds:

- **`corpus.txt`:** about 140 fixture torrents in families that each
  test a hard case: release-name noise, seasons and episodes, years in
  titles, CJK, plurals and stems, compound tokens (`x264`, `WEB-DL`,
  `DD+5.1`), title against path matches, junk, swarm health, Adult
  beside mainstream titles that share its words, and hash-named folders.
  Every title, person, group and site is invented; no real torrent name
  is used. The format is in the file's header.
- **`judgments.txt`:** about 190 queries, each with a one-line rationale
  and grades: 3 exactly what's asked, 2 a right answer, 1 related, 0 not
  relevant, and `x` for a torrent that must never be shown (hidden
  Adult, a negated word, a field the query scoped away).
- **`baseline.txt`:** the committed figures the gate compares against,
  with a hash of the corpus and judgments.

Judgments describe the ideal ranking, not today's. The swarm-health and
junk families score below 1 until the phase-2 priors and junk penalty
land (§8); the worst-queries list shows what each family still lacks.

### The measures

- **NDCG@10:** gain `2^grade − 1`, discount `log2(rank + 1)`, divided by
  the ideal order of every judged torrent. A query with nothing to find
  (only `x` judgments) scores 1 if nothing forbidden shows, else 0.
- **MRR:** one over the rank of the first result graded 2 or 3 (or 1,
  when nothing is graded higher), within the top 50.
- **Recall@50:** the share of torrents graded 1–3 in the top 50.

Unjudged results count as 0. MRR and recall average over the queries
that have something to find.

### The gate

`--gate` fails when:

- overall NDCG@10 falls more than `--tolerance` (default 0.001, enough
  for the baseline's rounding) below the baseline;
- any `x` torrent is in any query's results (every query must match
  fewer than 50 torrents, so one page holds them all);
- the corpus or judgments changed since the baseline was written.

### Updating the baseline

When NDCG@10 beats the baseline by more than the tolerance, the run
prints a WARN line: raise the baseline in that PR.

Update it deliberately, in the PR that causes the change, and say why
in the PR description (`docs/decisions/2026-10-22-R-relevance.md`):

- **A ranking change that improves NDCG@10:** raise the baseline, so
  the gain is kept.
- **A ranking change that lowers it on purpose:** only with the reason,
  and the worst-queries list before and after, in the PR.
- **New or corrected judgments:** judge from the ideal, never from what
  the ranking returns today, then rewrite the baseline.

```sh
cargo run --release -p lodestar-bench --bin relevance -- --write-baseline
```

### The real-name set

`bench/relevance/real/` is a second set in the same format: about 100
names of real, openly licensed works (Linux and BSD releases, free
software, open movies, public-domain books, films and audiobooks, CC0
music and open data), judged by 74 queries. `SOURCES.md` lists each
source and its licence; nothing in it comes from a crawl or an import.
CI gates it after the synthetic set. `--dir` points every command above
at it, and its baseline is updated by the same rules:

```sh
cargo run --release -p lodestar-bench --bin relevance -- --dir bench/relevance/real                   # report
cargo run --release -p lodestar-bench --bin relevance -- --dir bench/relevance/real --gate            # as CI runs it
cargo run --release -p lodestar-bench --bin relevance -- --dir bench/relevance/real --write-baseline  # rewrite its baseline
```

### Scoring an existing data directory

```sh
relevance --data-dir /path/to/data --dir /path/to/set            # report
relevance --data-dir /path/to/data --dir /path/to/set --held-out # aggregates only
```

`--data-dir` scores a Lodestar data directory (`lodestar.db` and
`index/`) instead of building one from a corpus. `--dir` holds the set's
`judgments.txt` and `baseline.txt`, and there's no `corpus.txt`.

- **Judgments** use the grammar above, with each torrent keyed by its
  40-hex-digit v1 info hash (a v2-only torrent: the first 40 digits of its
  v2 hash). Judged torrents the store doesn't hold are counted and left
  out of the scores.
- **It opens read-only.** It refuses while Lodestar is running, when the
  store wasn't closed cleanly, and when the store or index is at another
  schema. It never migrates or rebuilds, and the index must be writable
  (a tantivy reader locks `.tantivy-meta.lock`). A run holds shared locks
  on the server's lock files, so a Lodestar started during it fails to
  start, reporting the index as locked.
- **The baseline** records the judgments' hash, the store's torrent
  count and the index version. `--gate` fails if any of them changed.
- **`--held-out`** is for judged sets that must stay on the machine. It
  prints only the overall figures and counts, never a name, hash or
  query. Its errors give only a line number, and it writes nothing.

The full grammar and the rules are in the module docs:
`src/bin/relevance/judgments.rs` and `src/bin/relevance/data_dir.rs`.

## Fixture backend

`lodestar serve --fixture [DIR]` runs the real server over a data
directory with known contents (build plan §1.3 seam 2). Screens, e2e
tests, the v0.5 exit and the user-doc screenshots use it instead of the
W6 mock. `lodestar_bench::fixture` builds it; the server only adds
`auth.json` and `seal.key`, as on any first start. It's in the
binary through the default-on `fixture` feature of `lodestar` (about
690 KB stripped); `--no-default-features` builds leave it out.

```sh
# A temporary fixture, removed when the server stops cleanly:
LODESTAR_FIXTURE_PASSWORD='correct horse battery' lodestar serve --fixture

# A kept one: built on the first run, reused after that.
lodestar serve --fixture /tmp/lodestar-fixture
```

- **Offline.** The DHT is off and locked off, and blocklist files,
  subscriptions and their refresher are off. With no DHT there's no peer
  finder, so nothing is fetched.
- **Local.** It binds `127.0.0.1:8090` unless `--config` or
  `LODESTAR_HTTP_BIND` names another address, and warns if that address
  isn't loopback. `data/config.toml` and `$LODESTAR_DATA_DIR` are never
  read.
- **Safe with `DIR`.** It builds in an empty or new folder and reuses
  one that holds a `fixture.json` of the current format. It refuses
  anything else with exit status 3 and writes nothing, so it can't touch
  a real install. Delete the folder to rebuild after `FORMAT` changes. A reused folder
  keeps what it was built with, even after the generator or classifier
  changes; rebuild for screenshots.
- **Sign-in.** The setup token is printed as on any first start. With
  `LODESTAR_FIXTURE_PASSWORD` set, that password claims the instance
  first. There's no built-in password.

### What it holds

- **About 200 hand-specified torrents.** Twenty films in four versions
  each (The Lantern Keeper has six, for siblings and Compare), series
  packs and episodes, albums, ebooks, audiobooks, software, games, photo
  sets and comics.
- **2,000 generated torrents.** These come from `synth::Generator` with
  a fixed seed. The generator's real release-group and tracker names are
  replaced with invented ones (`fixture::sanitize`).
- **Six imports** from a bitmagnet source.
- **Edge cases, each a known count:** Adult (detected, and one by an Is
  adult correction), filter-hidden, private-source, pure v2 and hybrid
  with padding files, a GBK name, a 1,200-file pack, and two ambiguous
  names resolved by their files.
- **Swarm health:** never scraped, scraped zero, every seeders and
  trackers bucket, DHT-only, a suspect swarm, an unanswered first scrape
  and 10–14 days of history.
- **Insights over 35 days:** `rollup_hour`, `cohort_hour` (final and
  incomplete cohorts, every loss reason), `events` (start, stop,
  intensity, pause, resume) and `index_watermark_hour`.
- **User data:** three saved searches (alerting, RSS-only, paused) with
  read and unread alerts, user items and two ordered collections. There
  are no API keys.

Every name is invented. Every timestamp is an offset from the anchor,
the build time rounded down to the hour. The crawler is quiet for six
hours after the 24 h, 72 h and 7 d marks, so "24 h", "7 d",
`discovered:<7d` and cohort finality match the manifest for six hours
after the build.

### The manifest

`fixture.json` sits beside the database. The builder computes it from
its own specification, never by asking the index or the API, so tests
can compare the API against it. Content types come from the stored
classification, which is the index's input. It holds:

- `format`, `anchor`, `seed`;
- `counts`: total, stored, searchable, visible, and each edge case;
- `queries`: totals, plus every `type` and `ext` facet value, for
  browse, `lantern`, `type:movie` and `ext:mkv`, each with Adult hidden
  and shown, and for browse with `hidden=true`. Facets are disjunctive:
  each ignores the query's own clause on it;
- `discover`: Newest per tab, with its total and first five hashes;
- `swarm`: never-scraped and populated counts, and the buckets over
  browse;
- `cohorts`: per hour and source, the stages, losses, `in_progress`
  and `final`;
- `rollups`, `events`, `saved_searches`, `user_items`, `collections`;
- `torrents`: every hand-specified torrent with its id, hash, name,
  size, files, type, flags and swarm values (`null` when never scraped).

`bench/tests/fixture.rs` checks the builder: two builds give the same
data, the counts match `COUNT(*)`, and every edge case is there.
`crates/lodestar/tests/fixture.rs` checks the real binary against the
manifest.

### Pointing the web e2e at it

Build the UI (`npm run build` in `web/`), then `cargo build -p
lodestar`, which embeds `web/build`. Then start `lodestar serve
--fixture` on a free port with `LODESTAR_HTTP_BIND` and
`LODESTAR_FIXTURE_PASSWORD`. Make that Playwright's `webServer.command`,
with `baseURL` the same address, and don't install the OpenAPI mock for
those projects. Tests read expected numbers and hashes from the
manifest, never from the code.
