# X-regex-tie-order: Relevance order is the same whether regex matches are verified eagerly or lazily

**Model:** Opus (search ranking and query execution; correctness-critical). **Kind:** core.

## Why
`crates/search/tests/regex.rs` `lazy_verify_answers_as_eager_verify_did` fails on main for a proptest seed. Eager and lazy verification return the same three torrents, but in a different relevance order: eager `[30, 5, 46]`, lazy `[30, 46, 5]`. The `Discovered` order agrees. So one query's relevance order depends on how its regex matches were verified. Equal-scored results then come back in an order that changes with the verify path, and that breaks stable pagination (architecture §8: ranking, counts, pagination).

The failing seed, from CI on #1633 (it reproduces on main):
`cc 81cfc134684b13db205d6c092d7cf03feaa59d5a2980fc58406b3a5ff9fbc1f0`
Add it to the test's `proptest-regressions` file, so it runs every time.

## Do
1. Reproduce on main with the seed. Find why the order differs: different scores (for example, BM25 statistics or per-segment verification changing what is scored), or equal scores with an unstable tie-break between segments or verify paths.
2. Fix it in the product, not in the test: the relevance order must be deterministic and the same for both verify paths. If the scores really are equal, apply the documented tie-break (architecture §8; check `crates/search` for the existing secondary key) the same way on both paths. If the scores differ, make lazy verification score exactly as eager does.
3. Keep the property test as it is (it compares the whole read, order included). Add the regression seed and one focused unit test of the tie-break.
4. Measure the cost: the search bench's regex queries, p95 before and after, in the PR. No budget may regress beyond its line.

## Owns
`crates/search/src/**` (only what the fix needs), `crates/search/tests/regex.rs`, `crates/search/tests/proptest-regressions/**`, a new decisions file `docs/decisions/2026-12-22-X-regex-tie-order.md`, and this slice's own entries in `runner/slices.yaml` (placement only, per CLAUDE.md).

## Spec
`docs/architecture.md` §8 (search: ranking, pagination) and §16, `runner/standards.md`.

## Done when
- The seed and the full property test pass. Run the test 3 times with `PROPTEST_CASES=512`.
- CLAUDE.md's Rust checks pass: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- The PR states the root cause in one paragraph, with the bench numbers.
- /security-review on the diff (query execution on untrusted input).

## Note
Also seen in that CI run: `filter budget (§20.8)` measured 50.3 µs against a 50 µs line on a shared runner. It's not this slice's to fix; mention it in the PR only if your change touches the filter crate.
