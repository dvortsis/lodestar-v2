# X-regex-permit decisions

Bounds the live CPU cost of each regex request. RX-1's decisions file left this to this slice in its Export and Torznab bullet. The API lane's second review of #1082 raised the same point: a `/…/` search can hold a core for its whole 2 s budget, is never cached, and nothing limited how many ran at once (runner records r17). The runner approved the plan below on 2026-11-30, and the numbers are the runner's.

## What is limited

- **Concurrency: a pool of regex verify permits** (`crates/search/src/regex_permit.rs`). Every regex verify, on every path, runs through `RegexQuery::verify`. That covers search, facets, export, Torznab, saved-search, alert and live percolation, and anything else that compiles a query with one. Each segment's verify takes one permit first and gives it back when it returns or unwinds (an RAII guard). A thread never holds two, so nothing deadlocks.
- **Verifying on the caller's thread** (security review). `SearchIndex::search_page` and `matching_ids` didn't seal, so their verifies ran inside the scorers, on the index's few search threads (up to 4) that every search shares. A verify waiting for a permit, or holding one, would hold up plain searches there. Both now seal first (`seal_regex`), on the request's own blocking thread under the clauses' deadline, as leases, facets, recovery and percolation already did. The pool's threads then only read kept matches.
- **Size: half the cores, at least 1 and at most 4** (`for_this_machine`, `MAX_PERMITS`). That's 2 on a 4-core host and 4 on 8 cores or more. Regex work never takes more than half the machine's CPU, so the crawler, the pipeline and other work keep the rest. 4 is the search's own parallel cap (`SEARCH_THREADS`); past it, docstore reads dominate.
- **One pool for the process.** Two indexes in one process share it: during a rebuild, the old index serving and the new one share one CPU. `SearchIndex::with_regex_permits(n)` gives an index its own pool. Tests use it, and 0 means every verify stops at once.
- **Time: unchanged.** Waiting for a permit counts against the clause's 2 s budget (`VERIFY_BUDGET`), so a request's wall time stays bounded. The wait is a condvar wait, which wakes about every 50 ms to look at the cancel token, so a client that gave up stops waiting.
- **Waiters: at most 4 × permits** (`WAITERS_PER_PERMIT`). Past that, a verify stops at once instead of queuing, so a flood can't queue without end. A freed permit goes to a waiter before a newcomer. The cap bounds CPU, not threads: a search that doesn't seal verifies on the index's search threads (at most 4), and regex holders and waiters can fill them for up to 2 s, so plain searches on that index can still queue behind a flood, as they did before this slice. That's an accepted residual.
- **Work units: none.** The time budget already bounds the work, and counting candidates would only duplicate it.

## What the client sees

A verify that got no permit in time, or found the waiters full, stops exactly as a 2 s stop does. There is no new error code:

- Export: `422 regex_stopped`.
- Torznab: its error document (code 900, HTTP 503). Its `q` can't carry a pattern today.
- Facets: the `stopped` flags.
- Saved searches, alerts and live queries: they keep their watermarks and retry with RX-1's back-off.
- The results page: still says nothing until RX-2 wires the flag, as RX-1 recorded.

`docs/query-language.md` says a pattern search waits its turn while others are checked, and that the wait counts toward its 2 seconds. That file was added to this slice's owns by the runner.

## Accepted residuals (runner)

- **No per-client share.** One client can use every permit, so other clients' regex searches stop early. It can't slow plain searches. A share would tag each request's root token with the client id that leases use and cap each client at half the permits. That touches every API handler that builds a token. The global pool already bounds the CPU.
- **Saved-search back-off under a regex flood.** A client that keeps every permit busy makes saved-search and live regex verifies stop, which puts them into RX-1's back-off. The back-off is bounded at 1 hour, and their alerts come late, never lost.

## Possible follow-ups

- A log event or a metric for verifies stopped for want of a permit. Neither is in this slice: a log event needs `lodestar`'s logs catalog, and a metric needs `docs/metrics.md`.

## Tests

- `regex_permit.rs`:
  - the size rule;
  - no more than the permits run;
  - a drop gives a permit to a waiter;
  - a wait ends at the deadline;
  - a cancel wakes a waiter;
  - past the waiter cap, a request stops at once (and at 0 permits nothing waits);
  - a panicking holder gives its permit back.
- `regex_verify.rs`: a search's verifies (relevance and sorted pages, and `matching_ids`) run on the caller's thread, one per segment; a verify takes and returns a permit; with none free it stops at its deadline; a freed permit lets the next run; with none at all it stops at once.
- `tests/regex.rs`: with no permits, a search, a lease and its pages stop at once and say so, and plain words still work.
- `percolate.rs`: a saved search with no permit keeps its watermark, and the run's plain search still matches.
- `api` `search_live.rs`: export refuses a regex lease with no permit (`regex_stopped`), and plain words still export.
