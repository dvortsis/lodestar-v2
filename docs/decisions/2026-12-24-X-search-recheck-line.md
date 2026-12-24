# X-search-recheck-line decisions

After a rules change that makes the child-safety core hold more, Lodestar checks stored torrents again, and search shows only those already checked. Only Insights said so. Search says it too now, so nobody wonders why results change. The runner approved the plan on 2026-12-24.

- **The words are Insights' own,** from the same message keys (`insights_overview_exc_filter_core_gate_1` and `_2`), so the two can't drift apart. With a share done, the line has the percentage.
- **It stands where "still growing" does,** above the rows, over an empty result too, and not on the search home. One line at a time: a rebuild, then the index loading, then this, then "still growing".
- **It never moves painted rows.** It follows the rule of `2026-11-23-X-index-banner-late.md`: it comes, changes or goes only while no rows are on screen. The first rows wait for `/search/state` anyway (1 s at most), so it's normally there before them.
- **No polling.** It's read on each visit, and with each search while it's up. After the check ends, it goes with the next search or visit.
- **`/search/state` gains `core_gate: {phase, progress} | null`** (the runner agreed: the slice was to be web only, but the alternative was a second, heavier request to `/insights/overview` on each visit). Optional in the schema, always sent, as `catching_up` is.
  - **It sends less than Insights' `CoreGateProgress`:** the phase and the share, under the same names. The id range and the failure counts stay in Insights. It names no rule and counts no held torrent.
  - **It's the same for everybody who may read it.** Only a signed-in session can: the endpoint refuses API keys, as before.
- **A stuck check reads the same here.** Insights says what to do about it. There's no link to it, which would have cost more bytes.
- **What it costs the server:** the read takes 20 µs (median; 70 µs at the 99th percentile) while a check runs, and 3 µs otherwise, on a store with 5 million torrents, measured on a cloud machine. It's one seek for the highest id and a few settings by key, so it doesn't grow with the library.
- **Sizes** (runner, §2.26): "Search results" 48,330 → 48,452 B and "Search index-state banners" 4,639 → 5,441 B. Search's first load doesn't change.
