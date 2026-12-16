# X-cr-latency-regimes decisions (#1511)

The round tooling reads CR-SPEC-R1 rule 4.3 (discovery to searchable) by backlog regime, as the owner chose in `docs/owner-decisions.md` §2.115 (runner records r59). The series come from X-latency-searchable (#1499). Step-0 plan approved by the runner on 2026-12-16.

## The arithmetic
- **The two regimes**, over the rule 4 cohort `t_s`..end, with carry-in kept:
  - **Clear:** the total less the backlog series, per `le` bucket, in `_count` and in the drops (`discovery_to_searchable_dropped_total` less `discovery_to_searchable_backlog_dropped_total`). It passes only if Δclear{le="600"} ≥ 0.95 × (clear count + clear dropped).
  - **Backlog:** the backlog series. It passes only if Δbacklog{le="120"} ≥ 0.50 × (backlog count + backlog dropped).
  - Drops are charged above each bound, as rule 4.3 already did. 600 s and 120 s are bucket edges, so nothing is interpolated.
- **Per-regime rules:** coverage (rule 4.2, ≥ 98 %) and the reported quantile (rule 4.4: p95 clear, p50 backlog, the first edge that reaches the share) apply to each regime. Coverage per regime, rather than once over every sample, is a runner §2.19 refinement of §2.115, flagged to the owner: a regime that lost more than 2 % of its samples isn't measured even when the total coverage holds.
- **The verdict (`latency_regimes.verdict`):**
  - `pass` only if every regime with samples passes;
  - `fail` if either regime misses while measured, even when the other isn't measured;
  - `not_measured` if a regime is below coverage, or both are empty;
  - a regime with no samples is `no_samples` and skipped, which covers all-clear and all-backlog runs.
- **Thin regimes** (runner's call under §2.26): a regime with 1 to 99 samples (counted plus dropped) is reported `thin: true`. This is information only and doesn't change the verdict. Each regime's sample count is always reported.
- **Reported beside it (`latency_regimes.context`):**
  - the backlog's share of the window, by time (Δ`fetch_admission_backlog_seconds_total` ÷ window seconds) and by samples;
  - Δ`fetch_admission_backlog_entered_total`, and whether a backlog held at the end;
  - `fetch_admission_waiters`: max, mean and end over the window's scrapes;
  - `fetch_admission_oldest_wait_seconds`: max and end.

## Not judged, never clear
- **A collection without the split** reads `not_judged`, reason `latency_regime_series_absent`. That covers the backlog histogram (every bucket and `_count`), its drops, the size gauge or the oldest-wait gauge missing at the window's start or end scrape.
  - The analyzer's `delta()` reads a series absent at both ends as 0. That would turn an old collection into an all-clear one, so presence is checked explicitly.
- **The backlog's size and oldest wait are required for judging** (`fetch_admission_waiters` and `fetch_admission_oldest_wait_seconds`; runner, §2.19 refinement of §2.115). The owner made exporting both part of the target. The backlog's state, entries and time aren't required: they're reported, or listed in `context.absent` when missing.
- **A data fault** reads `not_judged`, reason `latency_regime_data_fault`, listing each offending value. It covers any negative value in either regime (a bucket, the count or the drops, from a backlog series above the total or a falling counter) and buckets that aren't cumulative. Nothing is clamped.
- **Rule 6.10 doesn't require the new series.** An old collection's segment stays valid, and only rule 4.3 reads not judged.

## Where it applies
- **`gate` (rule 6.8, the CLI `gate`)** judges the split by default.
  - Its output carries `latency_rule`, `clear_p95_seconds`, `backlog_p50_seconds` and the whole `latency_regimes` block, in place of `p95`.
  - A not-judged rule makes the gate `not_judged` with that reason.
  - Its output carries `total_coverage` (every sample's), not `coverage`, since each regime's own coverage is in `latency_regimes`.
  - **Historical runs:** `gate --rule total` (Python: `gate(..., rule="total")`) keeps the old test and output, so a run from before the split is still judged by the spec it started under (revised path to 100 §8 item 8). `docs/soak/tools/README.md:223` ("`gate` and `effect` keep their behaviour for historical runs") isn't in this slice's owns. The runner may want to add "with `--rule total`" there.
- **Rounds (`gate-round`):** round 1 is judged as it was run, on the total p95 (`crawler_tests(report, 1)`, unchanged output). The round-1 golden verdict re-runs byte-identical (`test_gate_round.ManifestTests.test_the_committed_golden_verdict`).
  - Rounds 2 and later use the split: `tests.latency_rule`.
  - A not-judged rule adds its reason to the day's reasons, so the day is `not_judged`, never a valid miss.
- **Unchanged:**
  - the segment's total `latency` block and rule 4.5's reconciliation;
  - the A/B `p95_by_arm`;
  - the checkpoint projection.
  They aren't rule 4.3's gate test.
- **The segment report** gains `latency_regimes`. The markdown report gains a section for it.

## Collector
- `linux/collect.py` keeps the split and its context:
  - `discovery_to_searchable_backlog_seconds_bucket{le}` (the latency edges only);
  - its `_count` and `_sum`, and `discovery_to_searchable_backlog_dropped_total`;
  - `fetch_admission_oldest_wait_seconds` (X-admission-wait-gauge's follow-up);
  - `fetch_admission_backlog`, `fetch_admission_backlog_entered_total` and `fetch_admission_backlog_seconds_total`.
- None of them is required. That's 20 series, well under `MAX_SERIES` (512).

## Spec text
- **CR-SPEC rule 4.3, rule 6.8 and O3** note the split.
- **CR-SPEC-round1's 600 s restatements** note that round 1 was judged on every sample, as run. Round 1 isn't re-judged.

## Tests
`test_analyze_cr_regimes.py` covers:
- each regime passing and failing at its exact bound, with drops charged;
- all-clear, all-backlog and mixed runs, through collector-shaped segments;
- per-regime coverage, and thin regimes;
- an older collection, each required series missing alone, and a series missing at one end;
- data faults: negative count, drops and buckets, non-cumulative buckets and a falling counter;
- the gate and its CLI `--rule`, round 1 against round 2 at `crawler_tests` and `judge_day`, and the markdown.

`linux/test_collect.py` checks that the new series are kept and that none is required.
