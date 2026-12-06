# X-dra-search-toolbar: Design review DR-a-02, DR-a-05, DR-a-08 and DR-a-09 fixes (blocking, search toolbar)

Runner brief, 2026-12-06. Sonnet helper (UI). From the M8-DR-a design review (#1330, `docs/review/v1/early/findings.md`). DR-a-02 is Blocking and DR-a-05 Important, so this slice must land before the release/v1.0 cut. The runner reviews and tests the result before merge.

- **Branch:** `slice/X-dra-search-toolbar` from current main (after #1348, merged as 3e7e5f41). **PR title:** `X-dra-search-toolbar: Design review: DR-a-02, DR-a-05, DR-a-08 and DR-a-09 fixes (blocking, search toolbar)`.
- **Owns:** `web/src/lib/features/search/toolbar/ResultsToolbar.svelte`, `web/src/lib/features/search/toolbar/toolbar.css`, `web/src/lib/features/search/results/IndexState.svelte`, `web/src/lib/features/search/query/FilterStrip.svelte`, `docs/decisions/*-X-dra-search-toolbar.md`. Anything else is granted at step 0: the search strings (`web/src/lib/features/search/messages/**`, en and zh), the View menu, tests and e2e specs, size-limit entries.
- **Never beside X-dra-results-rows** (it owns `search/results/**`, which holds IndexState.svelte); it follows this slice. No API change: if DR-a-05's 7 turn out to need one, say so at step 0 and the runner slices it.
- **Communication:** message the runner (`send_message` to `@parent`) for step 0 and `ready <PR> <full sha>`.

## The findings (verbatim from the review)
- **DR-a-02 (Blocking; Search toolbar (results and browse); 700 to 1023 px (768 in the list), all themes):** The Filters button (40 px) overlaps the top of the "Index still growing" banner by 8 px. Measured at 700, 768, 900 and 1000 px; not at 1024 px and above, where the rail replaces the button. ![](images/dr-a-02-filters-overlap-768.png) Rules: Overlap at a listed width; §10.15. Suggested fix: Give the toolbar row its own height, or put the gap between the toolbar and the banner on the row, not on the count.
- **DR-a-05 (Important; Search browse, Discover; All widths, in browse):** The index banner says "Index still growing: 2,208 searchable" directly over the count "2,096 groups · 2,196 torrents"; Discover says "Newest 2,196 torrents". The API's browse `total` is 2,196, and 2,201 with `hidden=true` (5 hidden by filter rules). That leaves 7 torrents unexplained: neither screen says why the banner's number is larger. (The "N hidden" note is left out of a grouped count below 72rem by design, X-hidden-count-grouped, and shows at 1920 and 2560 px.) Rules: §10.4 (counts say what they count); `analytics-validation`; 01 P7 still partly open. Suggested fix: Find what the 7 are, then make the banner and the result count agree, or have the banner say what the difference is.
- **DR-a-08 (Polish; Search toolbar; 320 px):** The toolbar wraps to three rows: Filters, Relevance and List; then More alone, centred under them; then the count, right-aligned. The first result starts at y ≈ 372 (01 I2 had 515) Rules: §10.4 one-row phone toolbar (X-search-toolbar); `layout-spacing`. Suggested fix: Put More in the View menu below 360 px, and start the count on the left, on its own line.
- **DR-a-09 (Polish; Search browse; All widths):** "Clear all" shows in browse mode with nothing to clear (01 P6, still open) Rules: `application-interface-design` (no inactive controls). Suggested fix: Hide Clear all until a filter or query is set.

## Step 0
Send the runner:
- The real files and lines for each finding.
- **DR-a-02:** the layout fix (the toolbar row's own height, or the gap moved onto the row) and the widths you'll check: 700, 768, 900, 1000 and 1024 px. Every theme where control heights differ.
- **DR-a-05:** what the 7 are. Read the counting code (the banner's "searchable" figure vs browse `total`, with and without `hidden=true`) and say what each number counts. Then propose either making them agree or wording that says what the difference is, checked against `docs/ui-glossary.md` and §10.4. If the cause is server-side, say so; no API change in this slice.
- **DR-a-08:** More in the View menu below 360 px, and the count on the left on its own line. Say where the first result starts at 320 px before and after.
- **DR-a-09:** when Clear all shows (a filter or query is set) and what keyboard focus does when it disappears.
- **Size:** the first view now has about 2,679 B of Lighthouse room (#1348). Give the current `npm run size:ci` margins for the entries you touch and your expected change. Trim first if anything grows.
- The files you'll change, an estimate of changed lines, and the tests. Vitest for Clear all and the count wording. E2e at the listed widths: no overlap (a bounding-box check), and the first-result position at 320 px. Each must fail without its change.
Wait for the runner's go.

## Rules
- Owner UI rules in CLAUDE.md: tokens only (no hex), the §10.2 spacing ramp, `docs/ui-glossary.md` words, en and zh both.
- No fixed sleeps in tests; condition waits with deadlines of at least 10 s.
- Before pushing: `npm run check`, `npx vitest run`, `npm run build`, `npm run size:ci`, `npx playwright test` for the specs you touch (`PW_CHROMIUM_PATH=/opt/pw-browsers/chromium`; never `playwright install`).
- Check every claim in the PR body and the decisions file against the code and the tests before `ready` (B-7).
- Write the branch name out in full when pushing (`git push -u origin slice/X-dra-search-toolbar`). Push once per round of fixes.
- Follow `.claude/skills/steward/SKILL.md`. The runner merges.
