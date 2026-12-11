# X-filter-budget-undecided (builder brief, 2026-12-11)

**Slice:** X-filter-budget-undecided (its runner/slices.yaml entry is on main; read its notes in full). Core, Opus. Fresh Opus review.
**Branch:** `slice/X-filter-budget-undecided` from current `main`.
**PR title (exact):** `X-filter-budget-undecided: The §20.8 filter budget gate decides its noisiest case instead of failing undecided`
**Owns:** `crates/filter/tests/props.rs`, `docs/decisions/2026-12-11-X-filter-budget-undecided.md`.

## Source
runner records r33 (docs/decisions/, search for r33): main's "filter budget (§20.8)" job failed undecided twice since 2026-11-29 on one case (engine, packs on, 10,000 rules, mixed, at commit, from an always-adult source, from prepare's trail). Its passes spread 16–24% across both failures and fall steadily within each attempt, so the spread is the case's own (warm-up), not the host.

## Do
1. Make that case's measurement stable, for example a warm-up for it or more passes, so the gate reaches a decision. The budget, its cases and its statistic are the owner's and must not change; a looser threshold or a skipped case is not allowed.
2. Show it: run the budget test for that case a few times locally before 06:00Z, or not at all after 06:00Z (no CPU load runs 06:00Z–15:00Z; if it's past 06:00Z, rely on CI's filter-budget job and say so).
3. Decisions file: what changed, the evidence, and that the budget, cases and statistic are unchanged.
