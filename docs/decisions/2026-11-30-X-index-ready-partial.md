# X-index-ready-partial decisions

Slice `X-index-ready-partial` (runner queue item 3m, from X-test-vm): after a reindex or an import, the index read as ready and `/healthz` answered 200 from 0.6 s, while search results climbed from 0 to 200k over 25.9 s. The runner gave step 0 its go on 2026-11-30Z: option B, cheap counts only, glossary terms, and `/healthz`, `lodestar stats` and the status pill out of scope.

Owns: `crates/api/src/{search.rs,dto/search.rs,ops.rs}`, `crates/api/tests/search_recovery.rs`, `crates/lodestar/src/ops.rs` (one method), `web/src/lib/api/{openapi.json,schema.d.ts}` (generated), `web/src/lib/features/search/results/{recover.ts,IndexState.svelte,ResultsPanel.svelte}` and their tests, the search messages (en, zh), two entries in `web/.size-limit.mjs` and this file.

## What the climb was

- With no older index to serve (a reindex, or a new install), `Serving::open_or_rebuild` opens this version's index empty, and the live indexer fills it at one commit per 5,000 torrents or 2 s. 200k in 25.9 s is about 40 commits. No rebuild progress is set on this path, so nothing said the index was filling.
- An import made with the server stopped does the same on top of an existing index: the next start indexes the backlog in commits.
- A background rebuild (an older index serving, then a swap) doesn't climb: readers stay on the old index until the swap, and its banner already shows.

## Decisions

- **Option B: say it, don't hold readiness.** `/healthz` is the Docker and Unraid health check, and update probation reads it. A fill after a reindex of a large store takes a long time; failing health for all of it would mark the container unhealthy and could restart it or roll an update back in the middle of the fill. Partial results are useful meanwhile (`lodestar reindex` already says results fill in while it runs).
- **`/search/state` gains `catching_up: {searchable, total} | null`.** Optional in the schema, always sent, so older clients and fixtures stay valid.
- **The threshold is one live commit**, `LiveConfig`'s `commit_docs` (5,000), so no new number. A live indexer in step with the crawl is never that far behind for long.
- **Only cheap reads, per the runner.** No COUNT over the store per request:
  - `behind` is the store's highest id (`Store::max_id`, one seek of the rowid b-tree) less the live indexer's watermark (`IndexStats.watermark`, an atomic).
  - Ids are shared with unverified items, so `behind` can overstate the backlog. The total is the count the pipeline keeps (`Monitor::torrents`, through the new `OpsApi::stored_torrents`, no store read), and it has to agree: loading shows only when both are more than one commit ahead of what's searchable.
  - Before the pipeline's start-up count lands (seconds after a start on a large store, or the whole run if that count failed), `searchable + behind` stands in as the total. That total is an upper bound (deleted ids count too), so it goes out with `total_approx: true` and shows with "≈" (`docs/metrics.md`, Estimated).
  - The kept count adds writes and never subtracts deletes, so after a filter purge in the same run it can overstate the total during a catch-up. It only shows while the index is more than a commit behind, and the figure is one the status page already shows.
  - Only this build's index with its own live indexer reports catching up: never a fixed index, and never while a rebuild's progress is set (an older index serving during a rebuild, or after one failed, may have no live indexer, its watermark standing at 0). The rebuild's own banner covers those.
  - A live indexer that can't commit (a full disk) also reads as loading, with figures that stand still. Its errors show where they did before (the index's own status and logs).
- **Loading stands in for cold start and growing.** While `catching_up` is set, `cold_start` and `growing` read false: they'd say the crawl is young when the index is only filling from the store.
- **The banner.** "Search is still loading: {count} of {total} torrents searchable.", in the glossary's terms (`searchable`, `torrent`), with "≈" on an approximate total. A rebuild in progress wins over it; it wins over growing.
- **It's live, like the rebuild banner: a refinement of X-index-banner-late, for the runner to flag (§2.19).** X-index-banner-late lets the growing banner show or go only while no rows are on screen. The loading banner doesn't follow that rule:
  - It shows with the first answer. The rows wait for that answer at most `FIGURES_WAIT_MS` (1 s); an answer later than that adds the banner above painted rows and moves them down once, and it can take the place of a remembered growing line over them.
  - Its figures follow the index every 5 s, so the line can rewrap as the counts gain digits on a narrow screen.
  - It goes once the server clears the flag, which can move painted rows up once, as the rebuild banner's end does.
  - Why: holding it until a moment without rows would hide the one fact the slice is for (the results are partial) for as long as the rows stay on screen, and a frozen line would say an index that has caught up is still loading. The fill is rare (a reindex, a new install, an import made with the server stopped), as a rebuild is.
- **How the figures follow.** While the banner shows, IndexState reads `/search/state` again on each `crawler` snapshot (every 5 s) whose `searchable` moved. The shell already holds that topic open, so the stream doesn't reconnect, and no read happens once caught up. The follow lives in the on-demand IndexState chunk to keep the results chunk small.
- **Size (runner §2.26, 2026-11-30).** First load and the 45.0 kB ceiling are unchanged.
  - 'Search results (lazy)': 44,672 → 44,736 B, measured 44,707 B (+59 B). The reason is the new loading message (en, zh) in the shared search messages chunk and the panel's loading branch, after one trim round that moved the crawler follow into the banners chunk and cut the copy to one sentence.
  - 'Search index-state banners (on demand)': 4.1 → 4.16 KB, measured 4,100 B before the review's "≈" for an approximate total: the loading banner and its follow, with headroom the runner chose.

## Not covered

- No test runs the handler against a live `Serving` handle: the fill races the test. The pure rule (`catch_up_of`, including which way the subtraction goes and the no-live-indexer case) and the fixed-index answer are tested; `OpsApi::stored_torrents` is one line.

## Follow-ups, out of scope (runner)

- `/healthz` could carry a non-failing hint that search is loading.
- `lodestar stats` reads its index state from directories only, so a filling index reads Ready.
- The status pill could say "loading" while `catching_up` is set.
