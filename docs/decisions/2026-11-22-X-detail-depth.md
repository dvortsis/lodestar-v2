# X-detail-depth decisions (PR 1: the drawer and /t)

Runner brief, 2026-11-22Z, split into two PRs by the runner (`runner/` r14): this one covers I16, U13, U14, I28, I26 and 02 §5.5 for the drawer and `/t/{hash}`. The Compare "Differences only" toggle (P11, 02 §4e) is the next PR, `slice/X-detail-depth-compare`. Architecture §10.5.

## What changed

- **Swarm section (§10.5.4)**, a lazy chunk. A seeders and leechers line over time from `swarm_history` (daily samples, else weekly), a per-tracker table from `swarm_trackers`, and the DHT estimate with "≈" and the word "estimate". An in-house SVG line, not uPlot. A null sample or a missing bucket (more than 1.5 buckets between samples) breaks the line: gaps, never zeros. The value axis starts at 0 and names its unit; each sample's tooltip has the full date; a hidden table carries the same numbers.
- **Tracker URLs show the host only** (security, runner). A tracker URL can hold a private tracker's passkey in its path or query, so the host is the only part ever rendered, in cells, titles and aria text. An unreadable address shows "Unreadable address".
- **Technical details (U14)**, a lazy, closed disclosure: piece size, info hash and v2 hash, flags, metadata time and the junk score (the junk reasons stay in the Summary). The Summary now leads with size, files, discovered, last seen, seeders, leechers and trackers reporting; it shows junk reasons only when there are some. The "Swarm data" age line moved into the Swarm section.
- **Actions (§10.5 header, U13).** "Open magnet" is now "Open in torrent client", an outline button beside Copy magnet (the magnet link only; handing off to a configured client stays with X-client-handoff). The loose "Block this…" and "Open full page" buttons became one "More actions" menu, loaded on the first press so Bits UI stays out of the first view. In the drawer the actions sit in a row under the title, in the DOM too, so focus follows the visual order at every width.
- **With no download client** the More actions menu gets a last item, "Set up a download client…", linking to Settings > Integrations (runner, UX call after the review measured a layout shift from an inline hint). Nothing appears after paint; an unreadable settings read (offline, signed out) adds no item.
- **Back link on `/t/{hash}`:** "Back to Search", a real link to `/search` carrying the query string of the Search the visitor came from (read in `afterNavigate`, only when they came from `/search`), else plain `/search`. It doesn't use `history.back()`: opening the drawer pushes a `/t/…` history entry, so Back would land on that entry, not on Search.
- **ID links (02 §5.5):** an id becomes a link only when it matches the strict shape of a known scheme (imdb `^tt\d{7,10}$`, tvdb, anidb, anilist, wikidata), into a fixed https template with `encodeURIComponent`, `rel="noopener noreferrer"` and the external-link icon. A URL from the API is never used. `tmdb` and `mbid` get no link because the link needs a movie/tv or entity kind the API doesn't send.
- **I28:** the file filter has a visible label above it; the placeholder is a hint only.
- **I26:** the composition's list is hidden when there is one group, since it repeats the bar.

## Not done, and why

- **Full parsed metadata (I16).** Resolution, source, codecs, channels, HDR, container, group and edition exist only in `POST /compare` (2–5 hashes). `GET /torrents/{hash}`, the search hit and `/siblings` don't carry them. Nothing is faked; it needs a per-torrent field or `/compare` with one hash (server follow-up).
- **Favorite, Hide, Labels, Fix parse and "Not this one"** have no door to call yet, so the menu holds Open full page and Block this…. They join when their doors exist.
- **Per-tracker label** (only the host is known) and a "last check" per tracker beyond `at` are all the API offers.
- **`/alerts/{id}` back link** is outside this slice's paths: a follow-up.

## Size

- **Compare's size-limit figure rose with no real bytes added** (runner, §2.26). Compare loads the same 24 modules before and after, and their summed gzip moves 48,830 → 48,843 B (+13 B, chunk-name noise). The reported +0.25 KB is `own()`'s credit for chunks shared with other routes, which shifted when the new lazy detail modules joined the graph. Compare's limit is raised to the measured size on the merged tree, only if the module set is still unchanged.
- **"Detail sections (on demand)" 38.82 → 47.49 KB** (runner, §2.26). New on-demand depth, gzip: Swarm 3.8 KB + 0.6 KB CSS, Technical details 1.5 KB + its CSS, and the tracker "checked" time (RelativeTime) 0.9 KB. The entry leaves out the shared Menu chunks by name (Menu, bits-ui's index-client, scroll-lock, popper-layer-force-mount, floating-layer-anchor): RowActions already loads them on demand. "Detail actions menu (on demand)" (786 B, limit 0.79 KB: the "Set up a download client…" item and the pre-load ArrowDown handler) counts only `ActionsMenu`'s own chunk and its icons.
- **First views.** The drawer stays at 28.02 KB (limit 28.31); `/t/[hash]` 22.06 → 22.03 KB, limit 22.04 (the back link and the menu trigger; after the review the inline hint is gone, so the earlier 22.21 raise is given back); the new Swarm and Technical CSS loads with their lazy chunks, and the global CSS stays at 19.8 KB. "Detail identified-as" 2.00 → 2.84 KB (ID links).
- **The actions menu's items are text-only,** like the results' row menu (runner, r14). Reusing the find panel's `prohibit-bold` icon for Block made Rollup split it into a shared chunk and moved six Settings size entries by 2–255 B; text-only keeps the two menus consistent and leaves every Settings entry as it is on main.

## Known deviations (named for the runner and owner)

- **§10.5.1 summary:** piece size, flags, junk score, the scrape age and the info hashes left the Summary (U14). The scrape age moved into the Swarm section; the counts at the top have no freshness beside them until it loads. Junk _reasons_ stay in the Summary when there are some.
- **§10.5 header:** the actions sit in a row under the title inside the scrolling body, not in the drawer's sticky header, so Copy magnet scrolls away with the content. A sticky sub-header needs `ui/overlays/Drawer.svelte`, outside this slice's paths: a follow-up.
- **"Open full page" is a menu item that navigates**, not a link, so middle-click and "copy link" don't work on it. `Menu.svelte` has no link item; a follow-up can add one.
- The client hint is gone (see above).

## Baselines

- **Every theme's `/t` shot and the fixture's moved,** not only the sampled cells: the layout change reaches them all (runner, r14). The regenerated Riverstone cells, all 46 theme cells and the fixture's `/t` shot are kept, so the nightly all-themes and fixture runs stay green. I looked at the high-contrast light and dark, Dracula dark and the fixture shots: they differ from main only by the intended layout.
- **`search-drawer-1440` waits for the Technical details section** (`[data-section="technical"]`, 10 s deadline, no sleep) before the screenshot, so the baseline has no loading skeleton. That spec edit is in `search-results-adaptive.routes.test.ts`, approved by the runner.
