# X-regex-lazy-verify (builder brief, 2026-12-09)

**Slice:** X-regex-lazy-verify (runner/slices.yaml). Opus, core (search; untrusted input). A fresh Opus reviewer checks it, plus /security-review by the builder.
**Branch:** `slice/X-regex-lazy-verify` from current `main`.
**PR title (exact):** `X-regex-lazy-verify: Regex verify only the candidates the rest of the query keeps`
**Owns:** `crates/search/src/regex_verify.rs`, `crates/search/src/compile.rs`, `crates/search/tests/regex.rs`, `docs/query-language.md`, `docs/decisions/2026-12-09-X-regex-lazy-verify.md`. Refine at step 0: if percolation or the promoted row 0 needs another file (r17), stop and return the file list.

## Source
`docs/decisions/2026-11-23-runner-records-r16.md` (rv1082 item 3) and `docs/decisions/2026-11-24-runner-records-r17.md`; RX-1's decisions file `docs/decisions/2026-11-22-RX-1.md`; §8 and build-plan Track M7. Verification runs over every prefiltered candidate in a segment before the other required clauses narrow the set, so `word /x/` can stop (time/work budget) with half its matches.

## Do
1. Step 0 (yourself): read RX-1's verifier, its budget/stop rule and how compile.rs builds the regex clause. Pick: verify lazily on seek (remembering what was checked) or intersect with the required clauses first. Say which and why in the decisions file. r17: the same applies to percolation (verify only within a saved search's range) and the promoted row 0.
2. Results must stay identical where the old path finished (same hits, same order, same counts); only the work done changes, so `word /x/` no longer stops early when the other clauses narrow the set. Keep every untrusted-input bound (regex size, budget, timeouts) as strong as today.
3. Tests in crates/search/tests/regex.rs: a query that stopped early on main finishes now; equivalence (property test) between eager and lazy verification on random corpora/queries where both finish; the budget still stops a pathological regex. docs/query-language.md describes the behaviour if it documents the stop.
4. No CPU load tests 06:00Z-15:00Z (benchmarks only after 15:00Z). No fixed sleeps. Checks: CLAUDE.md "Before pushing" Rust checks.
