# G-v1-design: what the design review covered

Evidence for the gate from M8-DR, the review of the 1.0 interface. **The gate itself is a second, shorter look at the release candidate, which hasn't happened yet.** The method, the scripts and how to repeat it are in `docs/review/v1/README.md`.

- **Commit:** `9b9d403fa`, 2026-12-26, on made-up data.
- **Result:** nothing that blocks 1.0 beyond what X-dr-must-a fixes. 20 small findings and two choices, all placed in 1.0; the rest is for 1.1.

## Covered

| What | How much |
|---|---|
| Every screen, light and dark | 67 screens at 320, 390, 768, 1024, 1366, 1440, 1920 and 2560 px (1,070 captures) |
| The other 46 themes | every screen at the eight widths, each in one of them (536 captures); all 46 on Search, a torrent, Insights and Appearance at 390 px and Insights' pages at 1366 px (460) |
| Chinese | every screen at 390 and 1366 px |
| Setup and Welcome | 192 captures, at the eight widths |
| Workers | two real workers, at the eight widths (64 captures) |
| Updates | the eight widths |
| Pop-ups: dialogs, sheets, menus | 390 px light, 1366 px light and dark (887 captures) |
| States: loading, errors, paused, no answer, companions, updates | answered in the browser with made-up data |
| Access | keyboard, zoom, wider text spacing, forced colours, less motion, print |

No page scrolled sideways. The automatic accessibility check (axe) found nothing in English and three things in Chinese, which are finding 19.

## Not covered

- A real Windows or Unraid installation, a real update and a real crawl: the states were made up.
- A real phone, Safari and Firefox: everything ran in Chromium.
- A screen reader. Names and roles were read from the page, not heard.
- Pop-ups in Chinese, and in themes other than Riverstone.
- Text in Chinese by a native reader.

## The findings

| # | Finding | Fixed in |
|---|---|---|
| 1 | Builder: the value field too narrow on a phone | X-dr-small-a |
| 2 | Insights and About: short links centred in their target | X-dr-small-b |
| 3 | 320 px: the sort arrow over its word; a long chip past the edge | X-dr-small-a |
| 4 | Dark themes: selected text under 4.5:1 | X-dr-small-b |
| 5 | "Help" out of line; Help's "?" alone on a line | X-dr-small-b |
| 6 | A hovered result's buttons over its raw name | X-dr-small-a |
| 7 | Drawer: no gap above "Raw name" | X-dr-small-a |
| 8 | Cards: the backfill mark broken over lines, uneven gaps | X-dr-small-a |
| 9 | A pattern's chip named only "Filter" | X-dr-small-a |
| 10 | "Show padding files" out of line with its field | X-dr-small-a |
| 11 | 768 px: the Filters button taller than its row | X-dr-small-a |
| 12 | Filters: core rules too close together | X-dr-small-b |
| 13 | Overview: two settings that do nothing yet | X-dr-small-b |
| 14 | Updates: "Waits for you" didn't say what to do | X-dr-small-b |
| 15 | Save bar, Companions and Workers: edges, a repeated title, a dash | X-dr-small-b |
| 16 | Insights → Discover: "Download CSV" centred, a caption repeated | X-dr-small-b |
| 17 | Welcome: a focus ring on arrival. Alerts: rows' text sat high | X-dr-small-b |
| 18 | Forced colours: small charts disappeared | X-dr-small-a |
| 19 | Chinese: two buttons' names and two regions' names | X-dr-small-b |
| 20 | Chinese: several names for one thing, half-width marks, ungrouped numbers | X-dr-small-b |
| A | No screen had the adult setting for Torznab | X-dr-small-b |
| B | Email called TLS "recommended" beside a default of STARTTLS | X-dr-small-b |

A node with nothing to save was called stalled: X-idle-not-stalled.

## Later (1.1)

- With the browser's font at 200%, names in rows lose 3 px (7 px at 390 px). Text enlarged on an open page clips list rows until a reload.
- Setup puts Back left and Continue right; Welcome puts both left. Setup's last step has "Found so far" under its buttons.
- "so far" over chart lines; "512 seeders" beside an arrow and a dash; Compare stacked at 768 px; the layout of Sources' consent classes; the temporary logging settings; an empty Size chart with no results.
- Blocklist descriptions are in English on the Chinese page.
- Pages other than Insights print pale from a dark theme, with a dark band and a gap.
- With wider text spacing two long names in the table are cut.
- The search bar is narrower than the rows below it, and other choices of width.
