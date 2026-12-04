# X-crfix-search-api: Code review: WEBCORE-01 (blocking), SEARCH-05, WEBCORE-02 and SEARCH-08 fixes

Runner brief, 2026-12-04. Opus, core: the search API, the query engine's cost under load, and the results screen. From the 2026-11-13 full code review, re-checked against main on 2026-12-04 (runner records r32). The runner sends each finding's text by message.

- **Branch:** `slice/X-crfix-search-api` from current main. **PR title:** `X-crfix-search-api: Code review: WEBCORE-01 (blocking), SEARCH-05, WEBCORE-02 and SEARCH-08 fixes (search API, results and query docs)`.
- **Owns:** `crates/api/src/search.rs`, `crates/api/src/facets.rs`, `crates/api/src/suggest.rs`, `crates/api/tests/**`, `crates/search/**`, `web/src/lib/features/search/**`, `web/src/lib/api/openapi.json`, `web/src/lib/api/schema.d.ts`, `docs/query-language.md`, `docs/decisions/*-X-crfix-search-api.md`. Anything else goes to the runner first.
- **Spec:** `runner/standards.md` (§4: the client never computes counts; §5), `docs/architecture.md` §3 (search latency budgets), §10 (results), `docs/ui-glossary.md`, `docs/metrics.md`.

## Scope
1. **WEBCORE-01 (blocking):** "Matched in N files" never shows more than 20. The API sends the matched-file count (and whether it's capped) on each hit, and the row prints that, never a count computed from the truncated list.
2. **SEARCH-05 (important):** `/search` has no server-side time budget. Give the search (first page and cursor pages) a budget like facets and suggest, answer a clear 503-class error when it runs out, and consider a small concurrency cap. The budget number is a §2.26 call: propose it at step 0 with the p99 it leaves room for.
3. **WEBCORE-02 (important):** the "N results removed" announcement after Block this… comes from server numbers, or carries no number.
4. **SEARCH-08 (important):** `verified:`, `source:` and `network:` and the `verified:yes` default go into `docs/query-language.md`, with doc-example tests.
5. **Carried from #1285's review (polish, same file family):** bound the "closed during the wait" leg of `a_pause_waits_out_wake_ups_until_closed` in `crates/search/src/suggest/titles.rs`, so a regression fails within 10 s instead of hanging for the pause; consider `Drop for Titles` calling `wake.close()`.

## Step 0
Reply to the runner with: the API shape for item 1 (field names, the cap flag, OpenAPI change); the budget and error for item 2 with measured figures; item 3's source of numbers; size and owns. Wait for the go.

## Rules
- No fixed sleeps; condition waits need deadlines of at least 10 s. No CPU load tests 06:00Z-15:00Z.
- Regenerate openapi.json and schema.d.ts with the repo's tooling, never by hand. Run `npm run size:ci` for web changes.
- /security-review (item 2 is a denial-of-service fix) and a fresh second read before ready. Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
