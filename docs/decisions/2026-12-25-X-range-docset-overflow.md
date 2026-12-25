# X-range-docset-overflow decisions (PR pending)

Random query tests on `main` now and then panicked with "attempt to subtract with overflow", in Tantivy 0.27's cursor over a numeric range (`fast_field_range_doc_set.rs`).

- **The cause:** the cursor takes the distance from its last target to the new one, to choose how far to read ahead. An exclusion that holds a range and something else (`-(everything AND a size range)`) first moves the range to that group's own first match. The search then asks it about an earlier document, so the subtraction goes below zero.
- **Releases aren't affected.** They're built without overflow checks: the result wraps to a large number, which only resets the read-ahead. The answer comes from that one document's value. 200,000 random queries on a release build gave no panic and no wrong answer, by document set, count and top list. In a test build, 3,478 of the same queries panicked.
- **Tests now build Tantivy as releases do** (runner): `overflow-checks = false` for that package in the dev profile, which tests inherit. The same 200,000 queries then pass in a test build. Our own crates keep the checks, and Tantivy keeps its debug assertions.
- **What it costs:** Tantivy is the only dependency built again, once per cache.
- **What it gives up:** an overflow elsewhere in Tantivy no longer stops a test. Releases wouldn't stop on one either, and tests that compare results still see a wrong one.
- **Tests:** `crates/search/tests/range_exclude.rs` compares 90 exclusions of that shape and 2,000 random queries with a plain evaluation of every document, in under 2 s. Both tests fail with the checks on.
- **After 1.0:** a guard around range queries like the one around phrases (`seek_guard.rs`), which answers a question about an earlier document without asking the cursor. Then the line in `Cargo.toml` can go. To check first: that the cursor's document is a valid lower bound there, and what the extra step costs a search.
- **Not done here:** the entry's second point, that a match-everything filter scores differently by segment (runner).
