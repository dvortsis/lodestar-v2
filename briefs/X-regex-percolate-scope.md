# X-regex-percolate-scope (builder brief, 2026-12-09)

**Slice:** X-regex-percolate-scope (its runner/slices.yaml entry is on main). Opus (search, untrusted input). Fresh Opus review plus /security-review.
**Branch:** `slice/X-regex-percolate-scope` from current `main`.
**PR title (exact):** `X-regex-percolate-scope: A percolation run's first search and a promoted row's first due verify a regex only within the saved search's range`
**Owns:** `crates/search/src/percolate.rs`, `crates/search/src/regex_verify.rs`, `crates/search/tests/**`, `crates/api/src/search_live.rs`, `docs/decisions/2026-12-09-X-regex-percolate-scope.md`. If a file outside this list must change, keep it minimal and name it and why in the PR body.

## Source
runner records r49 (`docs/decisions/2026-12-09-runner-records-r49.md`) and #1382's decisions file (`docs/decisions/2026-12-09-X-regex-lazy-verify.md`, r17): later percolation runs already narrow a regex by the saved search's torrent-id range through `seal_where`; a run's first search and a promoted row's first due still take the unsealed path, narrowed by the query's clauses but not by the range.

## Do
1. Route a percolation run's first search and a promoted row's first due through the same range narrowing, so a stoppable run verifies only the torrents in its range. Results must not change.
2. This shifts the seal counts that the `cancel_at_seal` and `stop_at_seal` test hooks rely on (`crates/api/src/search_live.rs`, `crates/search/tests/index.rs`); move those with it, keeping each test's intent.
3. Tests: each of the two paths verifies only within the range (count what is verified), results equal to before, and the existing regex/percolate tests pass. No fixed sleeps.
4. Decisions file: what was narrowed, why results are unchanged, and the test-hook moves.
5. Run /security-review (or your forked equivalent) on the diff: patterns are untrusted input.
6. No benchmarks or CPU load tests between 06:00Z and 15:00Z.
