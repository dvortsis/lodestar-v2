# Relevance ranking

**Version 1.0 (2026-12-11).** This is the contract for how a search sorted by relevance orders its results, and for the gate that keeps that order from getting worse. It matches the code on `main` at that date. Each section ends with a **Source** line naming the code and tests that prove it. Where this page and the code disagree, the code is right and this page is the bug.

The plan it implements is `docs/architecture.md` §8. The query language itself is in [`query-language.md`](query-language.md).

## Contents

- [In short](#in-short)
- [Phase 1: the index's score](#phase-1-the-indexs-score)
- [Phase 2: name and title boosts](#phase-2-name-and-title-boosts)
- [The quality priors](#the-quality-priors)
- [Ties, windows and pages](#ties-windows-and-pages)
- [The plurals fallback](#the-plurals-fallback)
- [Not built yet](#not-built-yet)
- [Seeing a score: `explain=1`](#seeing-a-score-explain1)
- [The relevance gate](#the-relevance-gate)

## In short

A relevance search runs in two phases.

1. **Phase 1:** the index finds every match and scores it with BM25 (tantivy 0.27, its default parameters; Lodestar sets none).
2. **Phase 2:** the best 200 candidates at a time are scored again. Each unfielded word adds its score on the torrent's name and parsed title. The total is then multiplied by quality priors built from swarm health and the junk score.

```text
score = (phase1 + name boost + title boost)
        × seeders × freshness × trackers × junk × swarm_consistency
```

Text decides first. The priors are multipliers near 1, so they mostly reorder results whose text scores are close. A prior the server doesn't apply counts as 1.

A sort other than relevance (`size`, `seeders`, `discovered` and so on) uses none of this: the order is the field's.

**Source:** `crates/search/src/explain.rs` (module header) and `rerank` and `Priors::apply` in `crates/search/src/index.rs`; tantivy's version is in `crates/search/Cargo.toml`. Test: `the_parts_add_up_to_the_score_and_the_page_is_the_searchs` in `crates/search/src/explain.rs`.

## Phase 1: the index's score

| Clause | What phase 1 scores | Weight |
|---|---|---|
| Unfielded word (`orchard`) | BM25 on `text`, the name and every file and folder name together, without positions. The word is required there. | 1 |
| `name:` word | BM25 on the name | 1 |
| `path:` word | BM25 on file and folder names | 1 |
| `title:` word | BM25 on the parsed title (plus the stem tier, below) | 1 |
| Phrase or `NEAR`, unfielded | on the **name only** | 1 |
| Phrase or `NEAR` with a field | on that field | 1 |
| Prefix (`orch*`) or fuzzy (`~orchrd`), unfielded | name or path, whichever matches: name ×3, path ×1 | 3 / 1 |
| Prefix, fielded | a constant on that field | 1 |
| Word matched only by its stem in the title | a constant | 0.25 |
| A lone top-level `file:(ext:…)` | a constant, when nothing else in the query narrows the matches | 1 |
| The same beside another clause that narrows | nothing | 0 |
| Facts, tags, flags and ranges in the query | tantivy's own score for the term, set or range query | — |
| Ranges and swarm-health clauses checked in the collector | nothing | 0 |
| Negated clauses (`-cam`) | nothing; they only remove matches | — |

The constants are `NAME_BOOST` 3, `PATH_BOOST` 1, `TITLE_BOOST` 2 and `STEM_SCORE` 0.25.

A prefix matches as a set of terms and scores a constant, not BM25. Words nested under `|` are scored in phase 1 together with their name and title boosts (next section), since phase 2 adds those only for top-level words. Negated words add nothing.

**Source:** `compile`, `any_word`, `with_stem`, `per_field` and `phrase_field` in `crates/search/src/compile.rs`; the constants in `crates/search/src/schema.rs`; the prefix scorer is `ConstScorer` in `crates/search/src/prefix.rs`. Tests: `a_lone_extension_clause_keeps_its_priors_order` in `crates/search/tests/query.rs`.

## Phase 2: name and title boosts

Each unfielded word at the top level of the query adds two scores to its phase-1 score:

- **name:** BM25 of the word on the torrent's name, ×3;
- **title:** BM25 of the word on the parsed title, ×2.

Phase 2 runs when the query has such a word, or when the index has hot columns (the swarm data). The server always gives its index hot columns, so on a running server every relevance search re-ranks, and the priors apply even to a query with no words. Without either, the phase-1 score alone orders the results.

**Source:** `any_word` and the `boosts` built in `compile` (`crates/search/src/compile.rs`); `rerank` (`crates/search/src/index.rs`); `Lease::mode` in `crates/search/src/lease.rs` (`Mode::TwoPhase`). The server attaches hot columns in `crates/lodestar/src/services.rs` and `Ranking::apply` in `crates/search/src/rebuild.rs`. Tests: `ranking_without_hot_columns_is_text_only` in `crates/search/tests/query.rs`; `relevance_with_hot_columns_reranks_and_explains` in `crates/search/src/lease/tests.rs`.

## The quality priors

Each prior multiplies the text score. The values come from the server's swarm data (seeders, trackers reporting, last seen) and the torrent's junk score.

| Prior | Formula | Default weights | Unknown value |
|---|---|---|---|
| seeders | `1 + seeders · ln(1 + s)` | `seeders` 0.2 | never scraped: `unscraped_seeders` 1 |
| freshness | `floor + (1 − floor) · ½^(age_days / half_life)`, age since last seen in the DHT | `freshness_floor` 0.75, `freshness_half_life_days` 30 | never seen: one half-life old |
| trackers | `1 + trackers · min(t, cap) / cap` | `trackers` 0.1, `trackers_cap` 5 | never scraped: `unscraped_trackers` 1 |
| junk | `1 − junk · score / 100`, score 0–100 | `junk` 0.5 | no score: 1 |
| swarm_consistency | `suspect` when the swarm is flagged as fake seeding, else 1 | `suspect` 0.2 | not flagged: 1 |

So at the defaults a torrent with 100 seeders scores about 1.92× on seeders, one last seen 30 days ago 0.875× on freshness, and one with junk score 100 0.5×.

A swarm is flagged as fake seeding when one tracker claims at least 1,000 seeders and more than 50 times what the DHT and every other tracker report.

### Changing the weights

The weights are set in `config.toml` under `[ranking]`, with the names in the table. A name that isn't one of them is refused. Values are clamped:

| Key | Allowed |
|---|---|
| `seeders`, `trackers` | 0 or more |
| `freshness_floor`, `junk`, `suspect` | 0 to 1 |
| `freshness_half_life_days` | 0.1 or more |
| `trackers_cap` | 1 or more |

A weight that isn't a finite number (`nan`, `inf`) makes the configuration fail to load, with `ranking.<name> must be a finite number`.

**Source:** `RankWeights` and its `Default`, and `Priors::apply`, in `crates/search/src/index.rs`; `Ranking`, `Ranking::check` and `Ranking::weights` in `crates/lodestar/src/config.rs` (test `ranking_weights`); the penalty in `crates/lodestar/src/services.rs` (`swarm_flags::SUSPECT` from `crates/store/src/swarm.rs`); the fake-seeding test is `SUSPECT_MIN` and `SUSPECT_RATIO` in `crates/pipeline/src/health/aggregate.rs`. Tests: `ranking_uses_swarm_priors` in `crates/search/tests/query.rs`; `with_hot_columns_the_priors_scale_the_parts_to_the_score` in `crates/search/src/explain.rs`.

## Ties, windows and pages

- **Order:** score from high to low. Equal scores keep index order (the document address, lowest first), so the same index always gives the same order.
- **Windows:** phase 2 re-scores phase-1 candidates 200 at a time (`RERANK_WINDOW`). The first window is phase 1's best 200, re-ranked; the next is phase 1's next 200, and so on.
- **What that means:** order is exact inside a window. Across windows it follows phase 1, so a torrent that phase 2 would lift a long way can still stay on a later page. §8 sketched about 1,000 candidates; 200 was chosen to keep top-k upkeep inside the keyword budget at 10 million torrents.
- **Pages:** a search keeps its snapshot (a lease) while you page. Each cursor carries the bounds of the window it is in, so later pages continue the same order.

**Source:** `RERANK_WINDOW` and `rerank` in `crates/search/src/index.rs`; `Scored::rank` in `crates/search/src/lease.rs`; window bounds in `crates/search/src/cursor.rs`. Tests: `two_phase_order_is_exact_within_each_window` in `crates/search/src/lease/tests.rs`; `relevance_pages_past_the_window_stay_consistent` and `reranked_pages_follow_the_full_order` in `crates/search/tests/query.rs`.

## The plurals fallback

When a search finds fewer than 10 torrents (`STEM_FALLBACK_BELOW`) and a word in it has a light stem, Lodestar runs it again with the stem tier. If that finds more, its results are used and the response says `stemmed: true`. A torrent matched only through its stem scores the constant 0.25, so exact matches stay ahead. The tier covers unfielded and `title:` words that are one token, and matches the stem against the parsed title only. The decision is made once per search, from its total, so every page agrees.

**Source:** `STEM_FALLBACK_BELOW` in `crates/search/src/index.rs`; the decision in `Lease::new` (`crates/search/src/lease.rs`); `with_stem` in `crates/search/src/compile.rs`; the stemmer in `crates/search/src/stem.rs`. Test: `plurals_match_through_the_title_stem_as_a_fallback` in `crates/search/tests/index.rs`.

## Not built yet

§8 plans three more phase-2 features. None is part of ranking on `main`, and `explain` reports each as `null`:

| Feature | `explain` field |
|---|---|
| Phrase and proximity bonus | `phase2.phrase` |
| Exact-name bonus | `phase2.exact_name` |
| Cap on what matches only in file names can add | `phase2.file_cap` |

**Source:** the header of `crates/search/src/explain.rs`; `ExplainPhase2` in `crates/api/src/dto/search.rs`.

## Seeing a score: `explain=1`

`GET /search?q=…&explain=1` returns the first page with each hit's score taken apart. It explains only the first page, and a `limit` above 100 (`EXPLAIN_MAX`) is cut to 100. With a `cursor`, or an `offset` above 0, it is refused (`400 explain_first_page`), and so it is with `collapse=group` (`400 explain_collapse`). It uses the same lease and page as the search, so asking never changes the order.

| Field | Meaning |
|---|---|
| `ranked_by` | `relevance`, or the field a field sort used |
| `two_phase` | whether phase 2 re-ranked |
| `weights` | `name` 3, `path` 1, `title` 2, `stem_score` 0.25, `rerank_window` 200, as this server runs them |
| `hits[].phase1` | the phase-1 score; null under a field sort |
| `hits[].phase2.name`, `.title` | the summed name and title boosts |
| `hits[].phase2.phrase`, `.exact_name`, `.file_cap` | always null (not built) |
| `hits[].priors.*` | `seeders`, `freshness`, `trackers`, `junk`, `swarm_consistency`; null where not applied (counts as 1) |
| `hits[].score` | the score the hit was ranked by |

`(phase1 + name + title) × each prior` equals `score`, to float rounding.

**Source:** `crates/search/src/explain.rs` (`EXPLAIN_MAX`); `SearchExplain`, `ExplainWeights`, `ExplainHit`, `ExplainPhase2` and `ExplainPriors` in `crates/api/src/dto/search.rs`; the refusals in `run_search` in `crates/api/src/search.rs`. Tests: `a_field_sort_has_no_relevance_parts_and_explain_is_capped` in `crates/search/src/explain.rs`; `the_parts_add_up_and_the_ranking_is_unchanged`, `explain_is_capped_to_the_first_page` and `explain_needs_a_session_and_never_shows_a_hidden_torrent` in `crates/api/tests/explain.rs`.

## The relevance gate

A ranking change must not make results worse. CI checks that by scoring the ranking against hand-graded judgments.

### The sets

| Set | Folder | Torrents | Queries | What it is |
|---|---|---|---|---|
| Synthetic | `bench/relevance/` | 142 | 189 | invented names in families that each test a hard case: release-name noise, seasons, years, CJK, plurals, compound tokens, title against path, junk, swarm health, Adult beside mainstream titles, hash-named folders |
| Real-name | `bench/relevance/real/` | 102 | 74 | real, openly licensed works; each source and its licence is in `SOURCES.md` |

Each folder holds `corpus.txt` (the torrents), `judgments.txt` (the queries and grades) and `baseline.txt` (the committed scores). Their formats are in each file's header.

### Grades

| Grade | Meaning |
|---|---|
| 3 | exactly what the query asks |
| 2 | a right answer (another good release of it) |
| 1 | related, fine further down |
| 0 | not relevant (same as unjudged) |
| `x` | must never be shown: hidden Adult, a negated word, a field the query scoped away |

Judgments describe the **ideal** order, not today's.

### How a query runs

The bench builds a store and index from the corpus as the server does (one segment), with a fixed clock: the first torrent is discovered at 2026-01-01T00:00:00Z, the rest an hour apart. Nothing reads the network or the real clock, so every run prints the same.

Each query runs through the same path as `/search`: a lease, its first page of 50, with filter-hidden torrents and Adult left out (`without_hidden()` plus `-type:adult`). Every query must match fewer than 50 torrents, so the page holds every result. Two things differ from the API: judgments are parsed with `lodestar_search::parse`, which reads `KB`, `MB` and `GB` as powers of 1024 (the API reads them as powers of 1000), and the bench doesn't add the API's default `verified:` clause.

> [!IMPORTANT]
> The gate opens its index **without hot columns**, so none of the quality priors apply. It measures phase 1 plus the name and title boosts only. The corpus's seeder counts are written to the store but never reach the ranking, so the swarm-health and junk families can't score higher whatever the priors do. `docs/decisions/2026-11-12-M8-REL-1.md` records this.

### The measures

| Measure | Definition |
|---|---|
| NDCG@10 | gain `2^grade − 1`, discount `log2(rank + 1)`, divided by the ideal order of every judged torrent |
| MRR | one over the rank of the first result graded 2 or 3 (or graded 1, when the query's best grade is 1), within the top 50; 0 if none shows |
| Recall@50 | share of torrents graded 1–3 found in the top 50 |

Unjudged results count as 0. A query with only `x` judgments scores NDCG 1 if nothing forbidden shows, else 0, and is left out of the MRR and recall means.

### When the gate fails

`--gate` fails (exit 1) when:

- overall NDCG@10 is more than 0.001 below the baseline (the tolerance only covers the baseline's 4-decimal rounding);
- any `x` torrent shows in any query's results, whatever the average;
- the corpus or judgments changed since the baseline was written. The baseline stores an FNV-1a hash of both, with line endings normalised.

When NDCG@10 beats the baseline by more than the tolerance, the run prints a `WARN` line: raise the baseline in that PR.

### Baselines on `main`

| Set | NDCG@10 | MRR | Recall@50 | Queries |
|---|---|---|---|---|
| Synthetic | 0.9186 | 0.9247 | 0.9278 | 189 |
| Real-name | 0.8752 | 0.9459 | 0.6725 | 74 |

The gate compares NDCG@10 only; MRR and recall are reported.

### In CI

The job `relevance (§8)` runs both sets when a change affects the `lodestar-bench` crate (which builds on the search code), and is part of `ci-ok`:

```sh
cargo run --release -p lodestar-bench --bin relevance -- --gate
cargo run --release -p lodestar-bench --bin relevance -- --dir bench/relevance/real --gate
```

### Running it

| Command (after `cargo run --release -p lodestar-bench --bin relevance --`) | Does |
|---|---|
| *(nothing)* | report the synthetic set, with the 10 worst queries |
| `--gate` | as CI runs it |
| `--dir bench/relevance/real` | use the real-name set (works with every option) |
| `--worst N` | list the N worst queries with their results |
| `--all` | list every query |
| `--write-baseline` | record these figures as the baseline |
| `--tolerance T` | allowed NDCG@10 drop (default 0.001) |
| `--data-dir PATH --dir SET` | score an existing data directory, read-only, with judgments keyed by info hash |
| `--data-dir PATH --dir SET --held-out` | the same, printing only the overall figures; no `--gate`, `--worst`, `--all` or `--write-baseline` |

`--data-dir` refuses while Lodestar runs, when the store wasn't closed cleanly, or at another schema, and never migrates. Its baseline records the judgments' hash, the store's torrent count and the index version. The details are in `bench/README.md`, "Relevance".

### Updating a baseline

Update it in the PR that causes the change, and say why in the PR description:

- **NDCG@10 went up:** raise the baseline, so the gain is kept.
- **NDCG@10 went down on purpose:** only with the reason and the worst-queries list before and after.
- **New or corrected judgments:** judge from the ideal, never from what the ranking returns today, then rewrite the baseline.

Never raise the tolerance to get a change through.

**Source:** `bench/src/bin/relevance.rs` (`DEPTH` 50, `NDCG_AT` 10, `TOLERANCE` 0.001, `EPOCH`, `inputs_hash`, `shown`), `bench/src/bin/relevance/judgments.rs`, `bench/src/bin/relevance/data_dir.rs`; `bench/relevance/baseline.txt` and `bench/relevance/real/baseline.txt`; the `relevance` job in `.github/workflows/ci.yml`; decisions `docs/decisions/2026-10-22-R-relevance.md`, `2026-11-12-M8-REL-1.md` and `2026-11-29-M8-REL-2.md`. Tests: in `bench/src/bin/relevance.rs`, `ndcg_matches_a_hand_computation`, `mrr_falls_back_to_grade_one`, `only_the_top_ten_count_for_ndcg_and_fifty_for_recall`, `forbidden_results_are_counted_and_empty_queries_score_by_them`, `inputs_hash_ignores_line_endings` and `end_to_end_on_a_small_corpus`; `bench/tests/relevance_sets.rs` (`scores_match_a_hand_computation`, `opening_changes_nothing_and_the_baseline_gates`, `held_out_prints_aggregates_only`); `bench/tests/relevance_real.rs` (`the_set_is_well_formed`, `the_committed_set_passes_its_gate`, `the_gate_fails_when_a_known_good_result_drops_out`).
