# X-search-recheck-line decisions

After a rules change that makes the child-safety core hold more, Lodestar checks stored torrents again, and search shows only those already checked. Only Insights said so. Search says it too now, so nobody wonders why results change. The runner approved the plan on 2026-12-24.

- **The words are Insights' own,** from the same message keys (`insights_overview_exc_filter_core_gate_1` and `_2`), so the two can't drift apart. With a share done, the line has the percentage.
- **It stands where "still growing" does,** above the rows, over an empty result too, and not on the search home. One line at a time: a rebuild, then the index loading, then this, then "still growing".
- **It never moves the rows of the query on screen.** It comes, changes or goes only while no rows are shown, or in the frame in which a new query's rows replace the old ones. It never does on more rows of the same query, on a reload of it, or when an answer lands. The exceptions are below.
  - **This refines `2026-11-23-X-index-banner-late.md`** (runner, 2026-12-25), which waited for a moment without rows. Someone whose searches all match never had one, so the line went on saying "42% done" after the check had ended. A line that isn't true any more is worse than a small move as the results change.
  - **"Still growing" follows the same rule now,** with its figures. A new sort, or another change that brings a new list, counts as a new query, as it does for the list's scroll position.
  - **A rebuild and the index still loading stay live,** as `2026-11-30-X-index-ready-partial.md` has it. "Still loading" doesn't replace this line over painted rows, though: it comes with the next query's rows.
  - **When loading ends, this line or "still growing" takes its place as the answer lands** (runner, 2026-12-25), also over painted rows, which can move once on a narrow screen. The loading line has to go when loading is over, so something moves either way.
  - **The rows wait for the line's code** when the line is to show, also past the 1 s they wait for `/search/state`. If the code fails to load, the rows come without the line.
- **No polling.** It's read on each visit, and with each search while the last answer said that a check runs. That answer normally lands before the search's rows, and the line changes with them. If it lands after them, the line changes with the next search. While `/search/state` keeps failing, the line stays as it was, for more than one search.
- **`/search/state` gains `core_gate: {phase, progress} | null`** (the runner agreed: the slice was to be web only, but the alternative was a second, heavier request to `/insights/overview` on each visit). Optional in the schema, always sent, as `catching_up` is.
  - **It sends less than Insights' `CoreGateProgress`:** the phase and the share, under the same names. The id range and the failure counts stay in Insights. It names no rule and counts no held torrent.
  - **It's the same for everybody who may read it.** Only a signed-in session can: the endpoint refuses API keys, as before.
- **A stuck check reads the same here.** Insights says what to do about it. There's no link to it, which would have cost more bytes.
- **What it costs the server:** the read takes 20 µs (median; 70 µs at the 99th percentile) while a check runs, and 3 µs otherwise, on a store with 5 million torrents, measured on a cloud machine. It's one seek for the highest id and a few settings by key, so it doesn't grow with the library.
- **Sizes** (runner, §2.26): "Search results" 48,347 → 48,476 B and "Search index-state banners" 4,631 → 5,449 B, both measured with Vite 8.4.5. Search's first load doesn't change.
