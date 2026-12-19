# X-filter-clock-aside-b: filter rules with relative dates follow the clock

Runner brief, 2026-12-19Z. Follows X-filter-clock-aside (#1584), which added the filter clock tick (`crates/lodestar/src/filter_clock.rs`, settings key `filter.clock.through`). This slice extends the same tick to rules that use relative dates. The runner sends the exact scope by message.

## Rules
- Read `CLAUDE.md`, `runner/standards.md`, `.claude/skills/steward/SKILL.md`, and the #1584 decisions file (`docs/decisions/2026-12-19-X-filter-clock-aside.md`).
- Step 0 first: send the runner your plan (which rule scopes, how a window crossing is found, how the affected torrents are put aside or the core gated, the bounds at 50M, tests) and wait for approval.
- Public text (commits, PR body, decisions file, test names) describes the feature only. PR title: `X-filter-clock-aside-b: Filter rules with relative dates follow the clock`.
- Branch `slice/X-filter-clock-aside-b` from main.

## Owns (refine at step 0)
- `crates/lodestar/src/filter_clock.rs`, `crates/api/src/filters/**` (the clock tick), `crates/filter/src/**` (helpers to find relative-date terms), `crates/store/src/rules.rs` (put-aside plans), their tests, `docs/decisions/*-X-filter-clock-aside-b.md`.
- Not beside X-sec-S8-39 in `crates/store/src/filter.rs`; ask before touching it.

## Done when
- A relative-date rule's change of matches over time reaches served torrents on the next tick, with tests at the boundary, across a restart, and with the clock moving backward.
- `cargo fmt --check`, workspace clippy `-D warnings`, the affected crates' tests green. Fresh Opus review.
