# X-open-means-open decisions (PR pending)

Resting the pointer or the focus on a search result loads its details ahead of a click (§10.1). The server took every load for an opening. So moving down a list asked public trackers and the DHT about each result, and with the torrent cache turned on, the websites it asks too. Adult enrichment would have been next: its part of the API is prepared, but the shipped program doesn't wire it, so it never asked anyone. Turning such a source on means "when I open it", so now only opening a torrent asks (runner).

- **`POST /torrents/{hash}/opened`** (X-verify-opened-first) says that somebody opened a torrent. It carries what loading the details did before: the scrape's interest and the torrent cache's, under the same rules and limits, and the adult enrichment's for when it's wired. `GET /torrents/{hash}` asks nobody.
- **The drawer and the torrent's page already send it for every torrent,** once per opening, at the same moment as they load the details (X-verify-opened-first). Nothing waits for it, and a failure isn't shown or tried again by itself.
- **Until the torrent has come up, a reload says so again:** Retry after an error, or a page hidden as Adult that becomes visible while it's open. The first request may not have reached the server, or found the torrent hidden. Once it has come up, a reload is the same opening.
- **When the first counts are asked for** (the built app on the test mock, eight openings): the request leaves with the details' own, 14 to 59 ms after the click, never later than it. So an opening without a rest asks no later than before. After a rest on the row, the server used to ask up to that rest earlier (about 0.25 s here).
- **Its answer is the same for every torrent,** so it says nothing about one that's unknown, hidden or held back.
- **What isn't an opening:**
  - resting on a result (`ResultsPanel.svelte`, by pointer and by focus);
  - copying or opening a magnet from a row or a menu (`detail/magnet.ts`) or in Compare (`Compare.svelte`), which needs only what's stored.
  - Nothing else in the app loads a torrent's details.
- **A link from another site to `/t/{hash}` is an opening** when a signed-in person follows it, as it already was for the scrape.
- **A search for a single hit asks nobody** (`limit=1`). The app sends those for a count, for a query's own text and for a torrent it already has. The block dialog's count asked about the top match before, even one a filter hides.
- **Unchanged:** the first ten hits of a search and of Discover's Newest, which is one, are still asked about (runner); an API key's read never counted; what's asked later while a drawer is open.
- **Words:** the setting says only what it turns off, and the two sources' texts don't say when they ask, so no text was wrong. The guide and `docs/operations.md` now say when Lodestar asks, whom, and what the scrape's switch doesn't stop.
- **Size:** the drawer and `/t` grow by 20 B. The drawer's gate goes from 29,082 to 29,102 B (runner's grant); `/t` stays within its gate.

## Tests

- The API: loading the details is no interest and offers nothing to the adult enrichment; opening one is, once, under the same limits (`api.rs`, `adult_enrichment.rs`); a key's read and a key's opening count for nothing (`keys.rs`).
- Also from #1796's review: an opened torrent hidden as Adult asks nobody (`adult_visibility.rs`), and the running feeder remembers an opened import, so opening it again starts no second lookup (`verify_feed.rs`).
- The server hands an opened torrent on: to the scrape and the torrent cache whatever the feeder does, and to the feeder only while scraping (`services.rs`).
- The app: twenty rows rested on send nothing, the one opened says so once, at once; an opening that failed or found the torrent hidden is said again on reload, one that showed it isn't (`model.svelte.test.ts`).
- A search for a single hit is no interest (`api.rs`).
