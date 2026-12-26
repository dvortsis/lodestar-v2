# X-va-insights-phone-b decisions: Insights starts with one row

The visual audit's VO-09 (2026-12-22): ten tiles stood before the first chart. **The owner decided on 2026-12-26 that one row of five replaces the stage strip and the KPI row.** §10.9.1, §10.9.2, §10.9.4 and §10.9.6 say so now, and `docs/metrics.md` §6.1 and §6.2.

- **Every number that was there still is,** in the tile of the stage it belongs to:

| Number | Now |
|---|---|
| The five stage numbers, their time bases, the exact counts for screen readers | The tiles |
| Searchable torrents (it stood in both rows), its change, "Includes an import" | Index |
| New searchable, its change, "+ N imported" | Index |
| Yield, its change, "No completed cohorts yet" | Discover |
| Time to searchable, median and 95th percentile | Fetch |
| Crawled and imported totals | The first line of Movement |
| Health and its reason | Beside Pause; under the title on paper |

- **Where the tiles go** (the runner, 2026-12-26): "Status" is no longer a section to scroll to, so Index goes to Movement. Discover goes to the funnel, whose first bar is the same number and which explains the share. This replaces the targets in `2026-10-23-S-insights-1.md`.
- **Which numbers must be equal** (the runner): Discover, Index and Serve equal the overview's own sections, and Discover, Fetch, Understand and Index their stage pages. Fetch and Understand can't equal the funnel's bars: those follow discovery cohorts, the tiles count by event time (§10.9.3). `reconcile.test.ts` holds both.
- **Understand and Serve have no second figure,** and none was made up to fill the tile.
- **Below 1024 px Health scrolls away** with the rest of the bar: the row that stays has no room beside Pause at 320 px. The sentence under the bar says the same in words.
- **"Paused" has no reason after it.** It was "The crawler is paused.", which says nothing more; with the VPN down, the line below gives the real one.
- **The change of a share is in points, without "%"** ("−3.2 points"; Chinese "−3.2 百分点"): "−3.2% points" could be read as a relative change. The digest, which said "−3.2%", says "−3.2 points" too.
- **A change in Chinese has the same digit grouping** as the number beside it ("+1,234").
- **"Insights overview" goes from 52,080 to 52,238 B** (the runner, 2026-12-26): measured 52,138 B plus the usual 100 B.
- **The crawler's own answer decides between Running and Paused** beside the button (the runner). The button follows `GET /crawler` and Health the overview; after a press they come one after the other, and "Resume crawler" could stand beside "Running". Degraded and its reason stay the overview's.
