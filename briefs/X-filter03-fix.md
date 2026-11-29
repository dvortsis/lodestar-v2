# X-filter03-fix: stored torrents follow the filter's changes (FILTER-03)

Runner brief, 2026-11-29. Opus, core (filter, store, pipeline, api), `/security-review` and an unanchored second read. Held finding: the finding, the owner's choice and the requirements go to the session by message only (docs/security/v1/README.md §5). Nothing in this brief, the PR, code comments, tests or the decisions file describes how the old code could be exploited.

- **Starts:** in the runner's next free slot, ahead of WK-13, once X-wk12-rail-full and X-flake-adult-visibility have merged (their owns overlap this slice's component-level owns).
- **Branch:** `slice/X-filter03-fix` from current main. **PR title:** `X-filter03-fix: stored torrents follow the filter's changes`.
- **Size:** the runner splits it at step 0 if the estimate passes about 3,000 changed lines.

## Owns
Component level, as `runner/slices.yaml` lists. Any narrower scope comes by message.

## Step 0
Before building, send the runner (by message) the design: the paths covered, the transaction shape, the bound for search, the tests, and the estimate. Wait for the go.

## Rules
- Tests assert invariants in general terms; no reproducer input in tests or seeds.
- Workspace fmt, clippy `-D warnings`, `cargo test --workspace`. Condition waits of at least 10 s, no fixed sleeps. No CPU load tests 06:00Z–15:00Z.
- Follow `.claude/skills/steward/SKILL.md`. `/security-review` before ready. Message the runner "ready <PR> <full sha>". The runner merges.
