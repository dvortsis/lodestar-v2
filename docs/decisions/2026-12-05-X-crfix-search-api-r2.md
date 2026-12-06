# X-crfix-search-api-r2 decisions

SEARCH-05 (important, search API): search requests had no server-side time budget, and nothing bounded how many ran at once. Part 1 was #1291 (`2026-12-04-X-crfix-search-api.md`). Architecture §8 (search) and §9 (API) are affected.

## Budget and slots (the runner's calls under owner-decisions §2.26, records r40)

- **`SEARCH_BUDGET` = 10 s per search request**, first page or cursor page, `GET` and `POST /search` and Torznab alike. The budget starts once the request has a slot. It is far past every §3 target (the slowest, a regex search, is 500 ms at p95), so only a runaway query meets it. The request's token carries the deadline into every pass: the estimate, the exact count, the page, collapse, explain and the matched files. The inner budgets (the exact count's 5 s, zero-result recovery) stop at it too, since a token's deadline is the earliest in its chain.
- **`SEARCH_SLOTS` = 8 searches at once**, twice `SEARCH_THREADS`. That keeps the four search threads busy while other requests read the store and serialize, without a pile of searches crowding them. A ninth request waits up to **`SEARCH_SLOT_WAIT` = 2 s** without holding a thread. Then it gets `503 search_busy` with `Retry-After: 2`.
- **The slot belongs to the blocking search, not the request.** `search::guarded` moves the permit into the blocking task. A client that disconnects cancels its search, but the slot frees only once the search has stopped. Otherwise connecting and dropping at once could run more than 8.
- **`503 search_timeout`** ("The search took too long. Narrow it, then try again.", `field: q`) has no `Retry-After`: the same query would time out again. `search_error` maps `OutOfTime` to it wherever it reaches a route.
- **Torznab** answers both with HTTP 503 and an `<error code="900">` document, as it does for `regex_stopped`, and adds `Retry-After` when busy. It doesn't use newznab's 500 "Request limit reached": *arr apps read that as an API quota and can disable the indexer.
- **Exempt routes:**
  - export is a streamed job with its own regex budget;
  - search_live is started by the server, not by a request;
  - facets, suggest and the hidden count each already have a budget of their own.
- **Files outside the brief, granted by the runner:** `crates/api/src/torznab.rs` (the gate and its two 503s) and the `crates/api/src/lib.rs` re-export of the gate and its constants, both implied by the Torznab ruling; Discover's one test line; and the web files in the section below.
- **One gate per process.** Production uses `SearchGate::default()`, a process-wide `OnceLock`. Tests inject a small one through `Extension<SearchGate>`, like `HiddenCountBudget`; a field on `ApiState` would have touched 75 constructors. Discover's direct `search_route` call in its test passes `None` (runner grant).

## Prefixes stop with their search

- **A prefix (`xx*`) is a term range, not a regex.** Tantivy's `RegexQuery` for `xx.*` built a segment's scorer by unioning every matching term's postings into a bitset, and nothing checked the token meanwhile. 64 two-letter prefixes over two fields ran to the end however soon the budget ran out: at 200k torrents, 120 ms against a 20 ms budget. `PrefixQuery` reads the same terms, `[prefix, prefix_end)`, and checks a per-thread stop every 256 terms and 64 posting blocks.
- **The stop is set per call, on the thread that builds the scorer.** `prefix::scorer` sets it and puts back what was there when it returns. Every per-segment loop that has a token builds its scorers that way: the lease's pages and scores, the field-sorted pieces, the counts and the file-index scans. A compiled query outlives the request that compiled it (a lease serves later pages under their own tokens), so the token can't live in the query. A path with no token builds as before, without stopping.
- **Matched files run for the whole page, under the token.** `SearchIndex::matched_files_page` builds each `file:(…)` clause's scorer once per file-index segment for the page's torrents, where it ran one tantivy search per hit, outside the budget and with no token. So `file:(aa* | ab* | …)` can't run past the budget on 200 hits. `matched_files_counted` is that function for one torrent.
- **A stop mid-prefix reads as its reason everywhere.** Each place that builds a scorer outside an executor (collapse's group counts and members, the two-phase rescoring, explain, the file index's exact pass) maps the stop through `stopped_or`. So a stop there is `OutOfTime` or `Cancelled`, never an internal error: an exact group count that runs out of its 5 s still falls back to the estimate.
- **Checked against the old query.** A proptest compares it with `RegexQuery` on every text field a prefix runs on. Its words include non-ASCII and multi-byte text, the last code point, an empty match and folding. `explain` names the match "AutomatonScorer" as before.
- **Measured at 200k torrents:** the 64×`xx*` OR fell from 122 ms (median) to 33 ms, and a 20 ms budget now stops it at 20.3 ms. The search-bench §3 figures are in the PR.

## Web

- **The results page says when a search took too long:** "This search took too long. Narrow it, then try again." A busy server keeps the existing "Lodestar is busy" text with its seconds (runner grant). The message adds 86 B to "Search results (lazy)", which had 7 B to spare, so its limit rises from 44,736 B to 44,836 B (runner, §2.26, 2026-12-05Z): a localised message, so zh users don't get the server's English. "Search Block settle" stays at 600 B; the overtaken check fits at 600 B exactly.
- **The Block note also stays unset when a newer search overtakes the reload** (part 1 covered a failed reload). Settle checks that the list isn't refining.
