# X-cr-latency-regimes: the crawler gate reads discovery to searchable by backlog regime

Runner brief, 2026-12-16. Opus, core. Slot 4.

## Why
The owner decided (`docs/owner-decisions.md` §2.115, recorded in runner records r59) how CR-SPEC-R1 rule 4.3, discovery to searchable, is judged:
- **No backlog:** for samples that never met a backlog, p95 ≤ 600 s.
- **Backlog:** for the backlog's samples, p50 ≤ 120 s. The backlog's size and oldest wait are reported with it.

X-latency-searchable (#1499, merged) added the series this needs. This slice makes the analyzer, its tests and the collector read them, so the crawler re-measure on the 1.0 release candidate (G-v1-crawler) can be judged by the new rule.

## Read first
- `docs/owner-decisions.md` §2.115;
- `docs/decisions/2026-12-15-runner-records-r59.md`;
- `docs/decisions/2026-11-02-CR-SPEC.md` and `docs/decisions/2026-11-27-CR-SPEC-round1.md` (rule 4.3 and its restatements);
- X-latency-searchable's decisions file and `docs/metrics.md`, for the series:
  - `discovery_to_searchable_seconds`, `discovery_to_searchable_backlog_seconds`;
  - `discovery_to_searchable_dropped_total`, `discovery_to_searchable_backlog_dropped_total`;
  - `fetch_admission_waiters`, `fetch_admission_oldest_wait_seconds`;
- `docs/soak/tools/analyze_cr.py`, its tests and fixtures, and the Linux collector under `docs/soak/tools/linux/`.

## Do
1. **The analyzer judges rule 4.3 in two regimes.**
   - **The clear regime:** the totals less the backlog series, for both the histogram and the drops. It judges p95 ≤ 600 s.
   - **The backlog regime:** the backlog series. It judges p50 ≤ 120 s.
   - **The report also gives** the backlog's share of the run, its size (`fetch_admission_waiters`) and its oldest wait (`fetch_admission_oldest_wait_seconds`).
   - **A collection without the backlog series** reads as **not judged** for this rule, never as clear.
2. **The collector** scrapes the new series and the oldest-wait gauge (X-admission-wait-gauge's follow-up).
3. **CR-SPEC-R1's restatements of the 600 s test** note the split. The round-1 record stays as it was run: no re-judging of round 1.
4. **Tests and fixtures:**
   - both regimes pass and fail at their bounds;
   - a run that's all clear, a run that's all backlog, and a mixed one;
   - an older collection without the series gives "not judged";
   - subtracting drops never goes negative (reported as a data fault, not clamped silently).

## Own
`docs/soak/tools/analyze_cr.py`, `docs/soak/tools/test_analyze_cr*.py`, `docs/soak/tools/fixtures/**`, `docs/soak/tools/linux/**`, `docs/decisions/2026-11-02-CR-SPEC.md`, `docs/decisions/2026-11-27-CR-SPEC-round1.md` and `docs/decisions/*-X-cr-latency-regimes.md`.
- Any other file needs a runner grant.
- The `runner/slices.yaml` entry exists; don't edit it or `runner/dashboard.yaml`.

## Process
- **Branch and PR:** branch `slice/X-cr-latency-regimes`; PR title `X-cr-latency-regimes: <title>`.
- **Step 0:** send the runner your plan before coding: the regimes' arithmetic, the not-judged rule, collector changes and tests.
- **The bar:** `runner/standards.md`. Run the soak tools' tests: `python3 -I -m unittest discover` in `docs/soak/tools`, plus any pytest the folder uses. Follow `.claude/skills/steward/SKILL.md`.
- **Reporting:** send the runner `ready <PR> <full sha>` with the Claude Code Remote MCP `send_message` tool, to session_01EYhgh4JX3AmHzKXPjYCoUg.
- **Pushes:** one per round, and never merge.
- **Text:** UTC with Z only, and no model ids.
