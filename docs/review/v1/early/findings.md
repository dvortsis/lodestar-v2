# M8-DR-a findings

Reviewed at `a5d73ef0`, on fixture data, at the eight widths and in the themes the [README](README.md) lists. Order of authority: `docs/owner-decisions.md`, then `docs/architecture.md` §10, then the contract docs, then `ui-design-skills` (`design-review` format; `analytics-validation` for the numbers).

**Severity** (runner brief):

- **Blocking:** wrong data, an unusable control, an axe serious or critical violation, or content clipped or overlapping at a listed width.
- **Important:** a clear break of §10 or a contract doc.
- **Polish:** everything else.

**Totals:** 3 blocking, 6 important, 14 polish.

## Strengths

- **Clean automated checks:**
  - none of the 1,176 captures scrolls sideways or has an element sticking out;
  - axe raised one violation (DR-a-01) across every route, width and theme;
  - every theme cell got the theme it asked for, with no contrast violations.
- **The wizard:** all 12 Setup and wizard steps pass axe at every width. A wrong setup token is refused on Continue (I13 fixed).
- **Search:** the drawer is a third column from 1366 px (I1 fixed). Rows keep size, seeders and time at 320 px. The Seeders presets are back (I6 fixed). Zero results now offer "Did you mean" (U8 fixed).
- **Insights numbers check out:**
  - The strip agrees with the stage pages: Fetch 413, Understand 409, Index 2.2K.
  - The funnel's step percentages are right: 1,082 / 2,022 = 53.5%, 413 / 1,082 = 38.2%, 409 / 413 = 99.0%.
  - The loss reasons sum to the Lost tile (1,401), with shares of all losses.
  - Searchable 2.2K equals Crawled 2,202 + Imported 6.
- **Filters & Safety:** rules and packs have names and plain descriptions (I5 fixed).

## Findings

| ID | Severity | Screen | Width / theme | What's wrong | Rule it breaks | Suggested fix |
|---|---|---|---|---|---|---|
| DR-a-01 | Blocking | Detail (`/t/…`), Swarm | 320 px, all themes | The "Trackers that reported" table's horizontal scroller (`.ls-detail-scroll`) can't be reached by keyboard: axe `scrollable-region-focusable`, serious, on the single-file and pack pages in all three cells. At this width the tracker host breaks mid-word ("tracker. / alpha.i / nvalid") and the Checked column starts off screen. ![](images/dr-a-01-swarm-table-320.png) | WCAG 2.1.1; §10.13 | Give the scroller `tabindex="0"`, `role="region"` and `aria-labelledby` its caption, as B3's fix did on Insights. Below about 400 px, stack each tracker as a row of facts, or break host names only at dots |
| DR-a-02 | Blocking | Search toolbar (results and browse) | 700 to 1023 px (768 in the list), all themes | The Filters button (40 px) overlaps the top of the "Index still growing" banner by 8 px. Measured at 700, 768, 900 and 1000 px; not at 1024 px and above, where the rail replaces the button. ![](images/dr-a-02-filters-overlap-768.png) | Overlap at a listed width; §10.15 | Give the toolbar row its own height, or put the gap between the toolbar and the banner on the row, not on the count |
| DR-a-03 | Blocking | Logs | 320 × 800 (390: 122 px, 600: 192 px) | The log's viewport is **2 px** tall at 320 px. Level, filter, five buttons, 14 component chips and the debug banner fill the screen, and the page doesn't scroll (document height = viewport). Lines exist but can't be read. 01 I17 has got worse at this width. ![](images/dr-a-03-logs-320.png) | Unusable control; §10.15; `responsive-layout` | Below 640 px, collapse the component chips and secondary buttons into a Filters sheet or menu. Let the page scroll, or give the viewport a minimum of about eight lines |
| DR-a-04 | Important | Top bar, status pill | All widths | The pill reads "Connecting…" until the first pointer or key event: it stayed so for 30 s on an untouched page, and became "Warming up · …" about 4 s after a mouse move. The server is connected the whole time, so the pill shows a state that isn't true. It's rated Important, not Blocking, because it's a connection label and not a figure: no count or value is wrong. Changed from 01 P5 ("Status unknown" for a second or two) | §10.3 (the pill shows live crawler state); §10.14 (truthful states); 01 P5 | If the stream must stay lazy for the first-load budget, show a neutral placeholder (the icon alone, or "Status") until it loads, not "Connecting…". Or start the pill's stream when the page is idle, without waiting for an interaction |
| DR-a-05 | Important | Search browse, Discover, Insights | All widths | Three totals for one index sit side by side with no explanation: the banner "Index still growing: 2,208 searchable"; the count right under it, "2,096 groups · 2,196 torrents"; and Discover's "Newest 2,196 torrents". The API agrees: `total` is 2,196 for browse, and `hidden=true` gives 2,201 (5 hidden by filter rules). The other 7 aren't explained anywhere on screen. The "N hidden" note counts only the rows on screen, so it shows nothing here | §10.4 (counts say what they count); `analytics-validation`; 01 P7 still partly open after X-hidden-count | Make the banner and the result count use one population, or have the banner say what the difference is ("2,208 in the index · 12 hidden by your filters"). Have the API count the hidden note over the whole result set, not the page (the client never computes counts, standards §4) |
| DR-a-06 | Important | Top bar, status pill | 1024 px and up | "Warming up · 0 harvested · 0 stored" sits beside "2,208 searchable". The pill counts since this start but doesn't say so, so it reads as an empty index | §10.9.3 (every figure names its time base); 04 U27 | Name the time base ("0 new since start"), or show the stored total when nothing is being harvested |
| DR-a-07 | Important | Detail, Related ("Other versions") | 320 and 390 px (touch), every cell | The pick checkboxes are 20 × 20 px under `pointer: coarse` and aren't wrapped in a label, so the target is 20 px. Seen in all 24 cells (6 per page) | §10.13 / standards §4: 44 × 44 px targets under `pointer: coarse` | Wrap the checkbox and the name in one label, or pad the checkbox to 44 px. If X-ctl-geometry's target pass covers this list, fold it in there |
| DR-a-08 | Polish | Search toolbar | 320 px | The toolbar wraps to three rows: Filters, Relevance and List; then More alone, centred under them; then the count, right-aligned. The first result starts at y ≈ 372 (01 I2 had 515) | §10.4 one-row phone toolbar (X-search-toolbar); `layout-spacing` | Put More in the View menu below 360 px, and start the count on the left, on its own line |
| DR-a-09 | Polish | Search browse | All widths | "Clear all" shows in browse mode with nothing to clear (01 P6, still open) | `application-interface-design` (no inactive controls) | Hide Clear all until a filter or query is set |
| DR-a-10 | Polish | Search rows | 320 and 390 px | Titles cut off about 80 px before the row's edge: the space is held for row actions that aren't shown at this width ("Ilsa Marrowfield - The Lanter…") | §10.4 rows; `responsive-layout` | Release the action column's space when the actions are hidden |
| DR-a-11 | Polish | Search and Discover rows | All widths | A torrent never scraped shows a bare "—" in the seeders slot, with no icon ("305 MiB — 6 days ago"). Screen readers hear "never scraped"; sighted readers can't tell which fact is missing | §10.12 (null is "—" in its labelled place); status is icon plus text | Keep the seeders icon before the dash, or show "— seeders" in the comfortable row |
| DR-a-12 | Polish | Search empty state | 320 px | A blank band of about 70 px between the intro paragraph and the example queries | `layout-spacing` (01 P6, changed) | Remove the fixed gap, or let the examples follow the intro at the normal paragraph step |
| DR-a-13 | Polish | Detail, missing torrent | All widths | The not-found page keeps the heading "Torrent" and a disabled Copy magnet button over the "This torrent isn't in the index" message | `application-interface-design` (error states without dead controls) | Drop the heading and actions on not-found; keep Back to Search |
| DR-a-14 | Polish | Detail | 1366 px and up | Three label/value lists start their values at three x positions (Summary 111 px, Parsed metadata 90, Release 93). The Help link floats about 50 px right of the action buttons | `layout-grids` (one alignment line per page) | One label column width for every list on the page; put Help in the header row's end slot |
| DR-a-15 | Polish | Compare | 768 px and up | The Composition bars differ in length (scaled to each torrent's size, `scale_bytes`) while all three read "100% video". Nothing says the length means size | `analytics-chart-selection` (every encoding labelled) | Say "Bar length: size" in the row label, or draw full-width bars and leave size to its own row |
| DR-a-16 | Polish | Compare against Detail | All widths | Compare shows "Trackers reporting 50 / 56"; the detail page says "Reported by 50 of 56 trackers checked" | `docs/ui-glossary.md` (one wording per fact) | Use the detail page's wording in Compare |
| DR-a-17 | Polish | Discover tabs | 320 px | The tab row scrolls sideways (`overflow-x: auto`), so nothing is lost, but its last visible tab is cut off ("Audioboo") and nothing shows that the row scrolls (01 P12, still open) | §10.15; `responsive-layout` | A fade or a More tab at the end; or wrap the tabs |
| DR-a-18 | Polish | Alert detail | 320 px | The header's controls wrap loosely: "3 new", the channel chip and the Active switch on one row, then Delete alone two rows lower | `layout-spacing` (proximity) | Put Active and Delete together in one action row under the query |
| DR-a-19 | Important | Search, results drawer | 1024 px (x-large, 1024–1365) | The drawer overlays the results as planned, but it covers the right half of every row and the end of the count ("7 groups · 12 torre…"), so the rows beside it show cut off mid-title. §10.15 says the x-large overlay "keeps the list visible" | §10.15 (x-large: the drawer overlays the results and keeps the list visible); 01 I1 (fixed from 1366) | Keep the overlay without a scrim, so the list stays visible. While the drawer is open, switch the covered rows to their narrow layout, or start the overlay below the toolbar so the count stays whole |
| DR-a-20 | Polish | Settings → Updates; About | All widths | With a release available (`updates-on`), the screen offers Check now and Skip this version but doesn't say how to install. "Pause automatic updates" shows while automatic installs are off on this installation. On the plain fixture, About says "Updates: not available for this installation" while Updates says the server "never checks". Two wordings for one state | `application-interface-design` (no controls for actions that can't happen); `docs/ui-glossary.md` | Say what installs the release on this kind of installation (or link to the guide). Hide Pause when automatic installs are off. Use one sentence for "this installation doesn't update itself" on both screens |
| DR-a-21 | Polish | Wizard → Rule packs | All widths | The closing paragraph ("To turn off a single rule…") is set at 16 px; the rest of the step is 14 px | §10.2 type scale; `typography-ui` | Use the step's body size |
| DR-a-22 | Polish | Settings → Companions | All widths (fixture) | Companions stays in the Settings navigation while the API answers 503 and the screen only says companions are switched off (01 I18, unchanged on fixture data) | §10.10.2 (screens that can't act are hidden) | Hide the entry, or show it under the overview's "Not available here" with the reason |
| DR-a-23 | Important | Many screens | 768 px and up (`pointer: fine`) | Text links and buttons under 24 px tall without spacing: every page's Help link (27 × 18), Download CSV (84 × 20), the Logs header links (18 high), Sources' group and source expand buttons (18–20 high) | §10.13 commits to WCAG 2.2 AA, and 2.5.8 (24 px targets) is an AA criterion | Give these links the dense control height, or enough spacing to pass 2.5.8. X-ctl-geometry, which is open, owns targets: fold these into it |

## Earlier findings on the in-scope screens

From `docs/review/2026-11-13-ui-ux/01-review.md` (B, I, P) and `04-plan-and-flow-review-moderate-user.md` (U). "Open slice" means a slice that isn't merged at `a5d73ef0` and already covers the item, so it isn't reported again above.

| Earlier | Status at `a5d73ef0` | Evidence or slice |
|---|---|---|
| B1 wizard raw keys | Fixed | Crawl intensity, Keep raw metadata, Database mapping limit, all with help |
| B2 no sign-out | Fixed | Overflow menu: Import, Logs, Help, About, Sign out |
| B3 Insights scroller | Fixed | No axe finding on any Insights route in any cell |
| I1 drawer at 1366–1463 | Fixed from 1366; changed at 1024 | A third column at 1366 and 1440; DR-a-19 at 1024 |
| I2 phone controls above results | Changed | First result at y ≈ 372 at 320 px; DR-a-08 |
| I3 rows clip facts | Mostly fixed | Facts drop whole; DR-a-10 for titles |
| I4 toggle labels | Fixed on Alerts | Alerts "Active"; the Sources switches weren't looked at closely |
| I5 Filters & Safety codes | Fixed | Names, descriptions, danger buttons |
| I6 Seeders facet unavailable | Fixed | ≥ 1, ≥ 5, ≥ 50 presets |
| I7 Discover unbuilt sections | Fixed | Only Newest shows |
| I8 year-wide bin | Open slice | X-charts ("a separate year bin") |
| I9 strip against funnel | Fixed | Validated above |
| I10 internal values as labels | Fixed | "Found by: DHT", Blu-ray, H.265 (HEVC), Ebook |
| I11 page frames | Mostly fixed | Shared page header (X-page-frame); DR-a-14 inside Detail |
| I12 finding a setting | Fixed in part | "Find a setting" and Start here are present; palette commands not exercised |
| I13 wrong token | Fixed | Refused on Continue |
| I14 Search before redirect | Fixed | Signed-out `/search` reached `/login?next=…` in 145 ms |
| I15 Table and Cards | Changed; open slice | One View control; raw name on cards is X-cards-raw-name |
| I16 thin detail | Fixed | Full parsed metadata, Swarm, actions menu, Open in torrent client, back link |
| I17 log on a phone | Worse at 320 | DR-a-03 |
| I18 controls that do nothing | Open on fixture | DR-a-22; Network & VPN is read-only on the fixture |
| I19 type drift | Open slice | X-ctl-geometry |
| I20 chart colours, loss bar | Open slice | X-charts (the loss bar is still one colour) |
| P1 chart axis | Open slice | X-charts (legends still end in a colon; ticks repeat the year and 00:00) |
| P3 settings nav current item | Fixed | The current item has a background |
| P4 boolean label rows | Open slice | X-field-layout (an empty row with ⋯ in Network & VPN and Storage) |
| P5 top bar | Changed | Overflow menu fixed; the pill is DR-a-04 |
| P6 empty search | Open | DR-a-09, DR-a-12 |
| P7 counts | Partly open | DR-a-05 |
| P8 touch targets | Open slice | X-ctl-geometry. At 390 px: row actions 44 × 32, Back to Settings 24 high, Logs links 18, About links 24; DR-a-07 and DR-a-23 are new instances |
| P9 wizard step list | Open slice | X-first-run. Below 768 px, finished steps show only an icon and a number |
| P11 Compare length | Fixed | "Differences only" |
| P12 narrow layouts | Partly open | DR-a-17 (Discover tabs); the filter rail and Logging verbosity weren't re-measured |
| P13 About links | Fixed | External-link icons |
| P2, P10, P14 | Not re-checked | Source and copy audits, out of a screen review's reach |
| U1, U2, U4, U6, U7 first run | Open slice | X-first-run |
| U3, U5 | Fixed | As I13 and B1 |
| U8 zero-result advice | Fixed | "Did you mean seeders:>5000?" |
| U9, U12, U16 | Out of scope | The query bar (M8-DR) |
| U10 facet order | Fixed | Type, Resolution, Size, Seeders, Release year, Discovered |
| U11 row facts | Fixed | Two-tier row |
| U13 hand-off | Fixed | Open in torrent client |
| U14 detail order | Fixed | Summary, then contents, then metadata, then swarm |
| U15 typed date range | Not exercised | The Discovered filter offers a Custom button next to 24 h, 7 d, 30 d and 1 y. Whether it opens typed From and To fields wasn't checked; X-row-rail (merged) listed typed dates |
| U17–U20 alert noun | Open slice | X-alert-noun ("New alert" is still on the Alerts page) |
| U21 Paused switch | Fixed | "Active" |
| U22–U24 download client | Open slice | X-client-handoff |
| U25 Insights front door | Fixed | "Lodestar is working…" leads |
| U27 pill wording | Changed | DR-a-04, DR-a-06 |
| U28 time zone | Not reachable | The fixture's time zone is UTC, so "Times in UTC" is also local time |
| U29 Settings start here | Fixed | Overview "Start here" and "Changed from default" |
| U30, U31 help | Fixed | Help per screen, `/help`, "What the words mean" |
| U26, U32, U33 | Not exercised | Intensity undo, Network & VPN editing and the `o` guard need interaction or non-fixture state |
| D1–D11 | Plan items | Settled in §10 by X-ui-plan-r5; not re-judged in a screen review |
