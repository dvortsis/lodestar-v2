# X-latency-searchable: Discovery to searchable within 10 minutes for 95 % of torrents

Runner brief, 2026-12-15. Opus, core (the crawler path and concurrency).

- **Branch:** `slice/X-latency-searchable`, from current main.
- **PR title:** `X-latency-searchable: Discovery to searchable within 10 minutes for 95 % of torrents`.
- **Owns (step 0 narrows them):** `crates/pipeline/**`, `crates/lodestar/src/**`, `crates/store/src/insights.rs`, `docs/decisions/*-X-latency-searchable.md`. Ask the runner before touching anything else (crates/dht, crates/peer-wire, crates/crawler-sim).
- **One at a time with any slice that shares its owns.**

## The finding (owner-decisions §2.112)
Round 1's two counting days measured `discovery_to_searchable_seconds` per arm. The gate (build-plan §0.6, CR-SPEC-R1 rule 4.3) wants a p95 of 600 s or less. Both candidates had a p95 of 3600 s. The cumulative bucket counts (seconds: count) on the two days:

| Arm, day | total | 60 | 120 | 300 | 600 | 1800 | 3600 | 7200 |
|---|---|---|---|---|---|---|---|---|
| B (all-on, Balanced), day 1 | 145899 | 112510 | 118887 | 118908 | 118914 | 134149 | 145899 | 145899 |
| B, day 2 | 142859 | 107962 | 115620 | 115669 | 115675 | 123777 | 142859 | 142859 |
| A (all-on, Aggressive), day 1 | 443635 | 311306 | 325452 | 343568 | 389701 | 412776 | 437257 | 443635 |
| A, day 2 | 447498 | 322278 | 337851 | 356175 | 405867 | 423396 | 432120 | 447497 |

Nothing was dropped (`discovery_to_searchable_dropped_total` stayed 0). B is plainly bimodal: about 81 % within 120 s, almost nothing from 120 to 600 s, then the rest between 600 and 3600 s. Some second path holds about a fifth of torrents for 10 to 60 minutes. Candidates to check, not conclusions: a retry or requeue delay after a failed metadata fetch, a peer-lookup backoff, a periodic batch or commit, a dedup or re-discovery path that keeps the first-seen time.

## Work
1. Find where the timer starts and stops (`crates/lodestar/src/metrics.rs` reads it; `crates/store/src/insights.rs` `record_searchable`) and what lies between.
2. Find the path that holds the 600-3600 s group. Show it with evidence: the crawler simulator, a test, or metrics the code already exports. Don't guess from the numbers.
3. Fix it so 95 % reach searchable within 600 s, without lowering throughput (the per-minute counts) or loosening any limit the owner set (§2.26: performance changes to owner-set numbers are the runner's call, so ask).
4. A test that would have caught it: on the crawler simulator if it can model the path, else a unit test on the timing logic. No fixed sleeps; wait on conditions with a deadline of at least 10 s.
5. If the measurement itself is wrong (the timer counts something it shouldn't), say so with evidence; the fix is then in the measurement, and the decisions file says why.

## Step 0
Send the runner (by message): what you found the path to be and the evidence, the planned fix, the files, an estimate of changed lines and the tests. Wait for the runner's go. If finding the path needs longer than a few hours, send what you have and ask.

## Rules
- Run the full pre-push list in CLAUDE.md. A fresh Opus self-review before the PR. No fixed sleeps.
- Follow `.claude/skills/steward/SKILL.md` and `runner/standards.md`. The runner merges.
