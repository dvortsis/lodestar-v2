# Visual audit of every screen, menu and layer

Part of the 2026-12-22 comprehensive audit. The main report is `FINAL_AUDIT_REPORT.md` in this folder.

- **Build audited:** `main` at `21a5b2c9`, served by `lodestar serve --fixture` (206 fixture torrents, crawler off, loopback only).
- **Audit only.** No application code, test, dependency or configuration was changed. Nothing here is a fix.
- **Result:** 125 findings (3 blocking, 37 important, 66 polish, 19 notes) and 22 opportunities. The machine-readable list is `VISUAL_FINDINGS.csv`.
- **No security or content-safety detail is in this file.** Every finding is about layout, wording or appearance.

## 1. What the owner asked for

1. "Conduct a full visual audit on every screen, menu, drop-down, etc."
2. "Use ui-design-skills and Lodestar 1 as inspiration (not copy) for the UI/UX."

So each screen was judged in this order: the owner's decisions (`docs/owner-decisions.md`), the §10 UI plan in `docs/architecture.md`, the contract docs, then the `ui-design-skills` for what those leave open. Lodestar 1 (`dvortsis/lodestar`, v0.9.1) was read as an example of what good looks like. Nothing is proposed that copies its look: no NextUI styling, particle background, blue accent or pill shapes.

## 2. The three findings that block

**VA-001. The results list is a short inner scroll box, and "End of the results" sits outside it.**
- A search with 50 results shows 11 rows (9.5 on a phone), then "End of the results" directly under them. The other 39 rows are inside a nested scroll box with no visible cue. The page itself also scrolls.
- Measured: list box 708 px high at 1366 × 900 (608 px at 390 × 800) holding 3,200 px of rows.
- Expected: §10.4 puts "End of the results" after the last row; one scroll region per axis.
- Fix: let the list run to the bottom of the window and render the end line as the last item inside it. The same root shows on Discover and alert detail (VA-062).

**VA-002. On a phone a grouped result's facts line is clipped to a sliver.**
- At 320 and 390 the first result ("+5 other versions") shows its title and then a 3 px strip of letter tops. Size, seeders and age can't be read. In Compact the title goes too. Two reviewers found this independently.
- Measured: row box 64 px, content 95 px, overflow hidden.
- Expected: §10.15 and decision `2026-12-06-X-dra-results-rows` ("no fact is cut").
- Fix: measure a grouped row's real height at the narrow tier.

**VA-003. A row with the "Suspect seeders" badge has its whole facts line sliced in half.**
- The badge wraps (icon on one line, text on the next) inside an 18 px line, so the badges, bar, size, seeders and age are all cut through the middle and the warning itself can't be read.
- Fix: make the badge a one-line, no-wrap tag.

## 3. Findings by area

| Area | V1 | V2 | V3 | V4 |
|---|---|---|---|---|
| Search | 3 | 9 | 8 | 2 |
| Detail | 0 | 2 | 4 | 0 |
| Compare | 0 | 2 | 1 | 0 |
| Discover | 0 | 0 | 3 | 0 |
| Alerts | 0 | 0 | 3 | 2 |
| Insights | 0 | 7 | 10 | 4 |
| Logs | 0 | 0 | 5 | 0 |
| Help | 0 | 0 | 4 | 0 |
| Settings | 0 | 9 | 12 | 3 |
| Shell | 0 | 5 | 10 | 4 |
| First run | 0 | 2 | 3 | 1 |
| Themes | 0 | 1 | 3 | 2 |
| Method | 0 | 0 | 0 | 1 |
| **Total** | **3** | **37** | **66** | **19** |

A tick (✓) after an id means the lead looked at the screenshot and agrees. The rest are reported by one reviewer with a screenshot and measurements, and were not rechecked. 26 of 125 are ticked, including all 3 blocking findings.

Evidence names are screenshot files. `out/` is the lead's capture set, which the scripts in `visual-scripts/` regenerate. `A/` to `D/` are shots the reviewers drove by hand; they are not committed (the repository keeps no bulk screenshots), so those findings are reproduced from the "Where" column.

### 3.1 Blocking (V1)

| Id | Area | Finding | Where | Status | Fix | Evidence |
|---|---|---|---|---|---|---|
| VA-001 ✓ | Search | The results list is a short inner scroll box and "End of the results" sits outside it, always visible, so 50 results look like 11 | Search, List, 1366 and 390, light and dark | new | Let the list run to the bottom of the window (or virtualise against the window) and render the end line as the last item inside it | `A/c-04-list-scrolled-mid-1366.png` |
| VA-002 ✓ | Search | On a phone a grouped result's facts line is clipped to a sliver; in Compact the title goes too | Search, 320 and 390, List and Compact, light and dark | new | Measure a grouped row's real height at the narrow tier; put the versions control on its own line | `A/m-00-x2.png` |
| VA-003 ✓ | Search | A row with the "Suspect seeders" badge has its whole facts line sliced in half; the warning text can't be read | Search, List, 1366 | new | Make the badge a one-line, no-wrap tag like the type and resolution tags | `A/c-01-tealdk-row-crop.png` |

### 3.2 Important (V2)

| Id | Area | Finding | Where | Status | Fix | Evidence |
|---|---|---|---|---|---|---|
| VA-004 ✓ | Search | "Builder" and "Natural phrasing" appear only after the first click in the query bar and push the page down 36 px (48 px on a phone) | Search, 1366 and 390 | prior U9, partly fixed; two recorded rules disagree (decision 2026-10-31-S-search-4 against the later §10.4 wording) | Reserve the row from first paint with two plain buttons and load the assist code on click | `A/q-01-after-focus-1366.png` |
| VA-005 ✓ | Detail | The detail drawer is part of the page flow (1,664 px tall), so reading it scrolls the list and "Copy magnet" away | Drawer from a result, 1366, light and dark | new (decision 2026-11-22-X-detail-depth names the sticky header as a follow-up) | Make the drawer stick to the window with its own scrolling body and a fixed header holding the title and actions | `A/d-02-drawer-scroll-1300-1366-light.png` |
| VA-006 ✓ | Search | Result rows don't read as separate, clickable things: no divider or gap, no hover change, arrow cursor, title in body ink at 14 px | Search and Discover lists, 1366, light and dark | new | Hover surface with a pointer cursor; a divider or 8 px gap between rows | `A/t-02-row-hover-1366-light.png` |
| VA-007 | Search | "Other versions" child rows look like a different list: same title five times, facts in arrow form at the far right | Search, expanded group, 1366 | prior I15 family, still open | Give children what differs as their title and the parent's fact order | `out/pop-search-q@1366-light--08-5-other-versions.png` |
| VA-008 | Search | Cards view is uneven (162–198 px cards on a 256 px pitch) and shows the technical facts the plan moved off rows | Search, Cards, 1366 and 390 | prior I15, still open | Reuse the Comfortable row's facts in the card and size grid rows to their content | `A/v-01-cards-1366-light.png` |
| VA-009 | Search | Table view: the Columns chooser opens in the page flow and pushes the table down; the Name column scrolls away; sortable headers look like the rest | Search, Table, 1366, 768, 390 | new | Open Columns as a popover, freeze Name, mark sortable headers | `A/v-07-table-sorted-1366-light.png` |
| VA-010 | Search | The query bar speaks syntax first: placeholder "…add a filter such as res:1080p"; autocomplete lists field codes only | Search, all widths | prior U16, fixed in Builder only | Plain-words placeholder; options as "Resolution res:" | `A/q-03-autocomplete-re-1366.png` |
| VA-011 | Search | Natural phrasing shows raw syntax chips, twice, with two primary buttons | Search, Natural phrasing preview, 1366 | prior U9, partly fixed | Use the filter-strip chip (words) and drop the rescue copy while the preview is open | `A/q-11-natural-preview-1366.png` |
| VA-012 ✓ | Search | The results toolbar mixes four text sizes (16, 16, 14, 12 px) and a non-standard switch | Search toolbar, 1366 | prior I19, still open | One size for toolbar text and the standard switch | `A/t-01-toolbar-crop-1366-light.png` |
| VA-013 ✓ | Detail | The detail page has two widths (header 720 px, sections 1,280 px), four label-column positions and file sizes 1,100 px from names | Detail page, 1366 and 1920 | prior DR-a-14, still open | One content width or a main column plus a Summary rail; one label column | `out/detail@1366-light.png` |
| VA-014 | Compare | Compare marks only some of the rows that differ (Size, File count, Seeders, Type are unmarked) | Compare, 1366 | new | Mark every row whose values differ | `A/k-11-compare-5-diffonly-1366-light.png` |
| VA-015 | Compare | Compare's file list has no limit: a 1,200-file pack prints in full (page 53,411 px tall) | Compare with the pack, 1366 | new | Show the first 50 with "Show all", or reuse the detail page's tree | `A/k-07-crop-top.png` |
| VA-016 | Search | Compact view on a phone cuts titles to four to six letters while size, seeders and age keep full width | Search, Compact, 390 | new | Drop age, then size, before truncating the title | `A/m-compact-390-x2.png` |
| VA-017 ✓ | Insights | The Insights context bar stays stuck to the top on phones (36% of the screen at 390, 48% at 320), covers the charts, and carries the one-tap crawler intensity control | Insights, 320, 390, 768 | new (extends prior U26) | Below the large tier stick only a one-row range control; move crawler controls to the Health tile | `B/crop-ins-390-sticky-chart.png` |
| VA-018 ✓ | Insights | Line charts lose half their width to fixed side padding on narrow screens (plot 168 of 324 px at 390) and show one date label | Every line chart, 320, 390, 768 | new | Scale axis gutters with the container; short date ticks | `B/insights@390-light--c4.png` |
| VA-019 ✓ | Insights | Compare draws the previous period as a second solid line in almost the same colour; stage pages use one grey for all three previous series | Insights with Compare on, 1366 | new | Draw the previous period as a filled band or a dashed, lighter line; say "percentage points" | `B/crop-ins-compare-chart.png` |
| VA-020 | Insights | Stage pages use a different tile, context bar and type sizes from the overview, and repeat the title three to four times | Insights stage pages, all widths | prior m5 I4, partly fixed | Use the overview's tile and context bar on stage pages | `B/crop-kpi-overview-vs-stage.png` |
| VA-021 | Insights | "More measurements" is mostly "Not available yet", with values 1,300 px from their labels | Insights stage pages, 1366 and 1920 | prior I25 (stage part), still open in a new form | Cap the list at about 480 px; fold unavailable metrics into one line | `B/crop-stage-more-measurements.png` |
| VA-022 | Insights | The overview shows ten tiles before the first chart; "410" appears three times above the fold | Insights, all widths | prior I25, partly fixed; needs owner (§10.9 names both rows) | Keep one status row | `B/insights@1366-light--t0.png` |
| VA-023 | Insights | Stage tiles wrap to five lines on phones; at 320 the range buttons wrap inside themselves ("24 / h") | Insights, 320 and 390 | new | Two columns under 480 px with 13 px sub-labels; no-wrap range segments | `B/crop-ins-320-bar-strip.png` |
| VA-024 ✓ | Settings | The Settings navigation is 1,472 px tall in a 900 px window, sticky, with no scroll of its own; the current item and lower groups go off-screen | Every Settings screen, 1366 | new | Cap the navigation at the window height with its own scroll; scroll the current item into view | `C/nav-scrolled.png` |
| VA-025 ✓ | Settings | On a phone "Cancel" is off-screen in the "Write torrent details to the log?" dialog; the three visible buttons all turn logging on, only the close button declines | Settings, Logging, 390 | new | Stack or wrap the footer buttons below 480 px, Cancel last | `C/last-privacy@390-light.png` |
| VA-026 | Settings | Heading sizes are inverted on the hand-built screens (13 px section headings over 16 px text; Filters title 20 px against 28 elsewhere; Keyboard column 576 against 720) | Filters & Safety, Blocklists, Outputs, Updates, Security, Sources, Keyboard, Appearance | prior I11, partly fixed | Route the hand-built screens through the generated screens' heading and label components | `C/settings-security@1366-light--0.png` |
| VA-027 ✓ | Settings | Each source's switch is off but labelled "Enabled" (Chinese "已启用"): the label is a state, not the thing switched | Settings, Sources, all widths, both languages | prior I4, still open | Label the switch "Use this source"; leave the state to the status tag | `out/zh-settings-sources@1366-light.png` |
| VA-028 | Settings | Overview "Changed from default" shows a raw key (group_versions), a value that equals the default, and plain words set in mono | Settings Overview, 1366 | new | Give the key its label; hide rows equal to the default; mono only for paths and addresses | `C/overview-changed.png` |
| VA-029 | Settings | "Find a setting" can't find anything on the hand-built screens (theme, density, shortcut, malware, backup, Change password) | Settings find box, 1366 | prior I12, partly fixed | Index the hand-built screens' controls; offer "Search help for …" when nothing matches | `C/nav-find-theme@1366-light.png` |
| VA-030 ✓ | Shell | In dark mode the dialog backdrop lightens the page instead of dimming it (the backdrop is the text colour at 40%), so the page is brighter than the dialog | Every dialog and the command palette, every dark theme | new | A dark neutral backdrop token at about 50% in both modes | `D/shell-palette-kbd@1366-dark.png` |
| VA-031 | Settings | Disabled checkboxes, radios and a locked switch are drawn at about 1.2:1 and are almost invisible | Notifications, Updates, Insights settings, Network; light and dark | new | Draw disabled controls at 50% or more with a muted outline; keep the reason beside them | `C/ctr-checkbox-disabled-Webhook-@light.png` |
| VA-032 | Settings | Phone targets under 44 px, including "Back to Settings" (24 px tall) on all 23 screens | Every Settings screen, 390 touch | new (prior P8 related) | Make "Back to Settings" a 44 px row; give stand-alone links a 44 px hit area on touch | `C/ph-c.png` |
| VA-033 ✓ | Shell | The status pill shows a pause symbol for "Ready"; idle, paused and VPN down share that symbol, and on phones the pill is the symbol only. The same moment is called Ready, Running and "Lodestar is working" | Top bar, all widths | prior m5 I2 and U27, partly open | One symbol per state (a tick for Ready) and one word for the healthy state | `D/c-bars-1366.png` |
| VA-034 | Shell | Opening a screen while the server is unreachable shows an empty picture frame and the same message twice | Any lazily loaded route, offline, 1366 and 390 | new | Hide the illustration on load error; one message with the retry countdown | `D/lost-nav-offline@1366-light.png` |
| VA-035 ✓ | Themes | In 16 themes every field, checkbox and button is outlined in a bright accent colour (Okabe-Ito dark: the same yellow as the "documents" data bars; Dracula light reads as errors) | All screens in Okabe-Ito, Gruvbox dark, Dracula, One light, Everforest, Ayu light, Rosé Pine light, Tokyo Night, Solarized, Catppuccin | new | Have the theme compiler derive the field border from the theme's ink and page colours and cap its chroma | `out/theme-search-q--okabe-ito-dark.png` |
| VA-036 ✓ | Shell | On wide monitors every screen hugs the left edge and stops at one of five widths (1032, 1304, 1560, 1896, full), while the top bar's controls sit at the far right | Every destination, 1920 and 2560 | prior L3, still open (Insights was centred then) | One centred shell container, two widths at most, with the top bar on the same container | `D/c-w2560.png` |
| VA-037 ✓ | First run | The Legal Notice step puts about 14 screens of text in a 384 × 450 px scroll box at 13 px; the checkbox and Continue are below the fold | Setup step 1, 1366 × 900 and 390 | new; needs owner if scroll-to-read is a legal choice (§2.38) | Keep the checkbox and Continue in view; show a short summary with the full notice one click away | `D/fr-setup-1-legal-vp@1366-light.png` |
| VA-038 | First run | The wizard's desktop progress list is twelve items in five ragged rows; the phone's compact stepper is better | Welcome wizard, 768 and up | prior P9, still open | Use the compact stepper ("Step 4 of 12 · Network check") at every width | `D/c-wz12.png` |
| VA-039 | Settings | Settings' "Find a setting" box has a border of about 1.2:1; in High Contrast dark it disappears | Settings navigation, every theme | new | Use the shared input primitive with the field-border token | `D/c-hc-dark.png` |
| VA-040 ✓ | Shell | Each destination frames its page differently: the Help link sits in seven positions, intro text is 13, 14 or 16 px, Alerts puts its primary button mid-row, About has no title | Search, Detail, Discover, Alerts, Insights, Logs, Settings, Help | prior I11 and DR-a-14, still open | One page header with fixed slots: title, intro, actions right-aligned, Help last | `B/crop-alerts-header-row.png` |

### 3.3 Polish (V3)

| Id | Area | Finding | Where | Status | Fix | Evidence |
|---|---|---|---|---|---|---|
| VA-041 | Search | The autocomplete panel is out of line with the query bar (16 px inset left, 68 px overhang right) | Search, 1366 | new | Match the editor's left edge and width | `A/q-05-autocomplete-active-1366.png` |
| VA-042 | Detail | The drawer's resize handle does nothing at 1366 (range 480 to 480) | Drawer, 1366 | new | Hide the handle when the range is zero | `A/r-02-drawer-resized-1366-light.png` |
| VA-043 | Detail | Detail header crowding: "Raw name" 2–4 px under the actions; on a phone four actions wrap beside both a close button and "Back to results" | Drawer and detail, 1366 and 390 | new | 16 px below the action row; one way back on a phone | `A/mm-c.png` |
| VA-044 | Search | At 1024 the list beside the drawer is a 128 px strip and the index note wraps to five lines | Search with drawer, 1024 | prior DR-a-19, partly fixed | Hide the note while the drawer overlays, or use the 480 px overlay below 1200 | `A/r-04-drawer-1024-light.png` |
| VA-045 | Search | An invalid query opened from a link is a blank page with one red line; when typed, old results stay with a stale chip | Search, invalid query | new | Show the Syntax examples under the error | `out/search-badq@1366-light.png` |
| VA-046 | Search | Selected preset buttons ("≥ 5", "30 d") differ from unselected only by a faint fill | Facet rail, 1366 | new | Primary border and medium weight, as the checkbox facets do | `A/f-02-presets-1366-light.png` |
| VA-047 | Detail | File tree: filter matches aren't highlighted and names aren't mono | Detail file tree | new | Wrap the match in the highlight token; use the mono family | `A/r-05-tree-filter-match-1024.png` |
| VA-048 | Compare | Compare small things: the "differs" marker sits 4 px high; the bar's length means size, unsaid; the empty state is off-centre; over the limit it lists hashes, not names | Compare, 1366 | new, except the bar (prior DR-a-15) | Align the marker, caption the bar, centre the empty state, list names | `A/k-differs-crop-x2.png` |
| VA-049 | Search | Phone toolbar and select mode: "More" drops to its own row in Compact; the count is centred; select boxes are drawn at 44 px; the bulk bar is two rows | Search, 390 | new | Keep the drawn box 24 px inside a 44 px target; left-align the count | `A/m390-search-a.png` |
| VA-050 | Detail | Missing torrent page shows the heading "Torrent", a disabled "Copy magnet" and a stray Help above the real message | Detail, missing torrent | prior DR-a-13, still open | Show only the message and "Back to Search" | `out/detail-missing@1366-light.png` |
| VA-051 ✓ | Search | The Search home hugs the left: a 370 px text block with two thirds of the page empty | Search, no query, 1366 | prior m5 P10, still open | See opportunity VO-08 | `out/search-empty@1366-light.png` |
| VA-052 | Search | "More filters" lists raw codes under "Has" (nfo, subs, sample, cue, repack) | Search, More filters | prior I10, mostly fixed | Plain labels from the glossary | `A/f-07-more-filters-1366-light.png` |
| VA-053 | Insights | Cards touch with no gap in two places, and paired cards have unequal heights | Insights, 1366 | prior m5 P8, still open | The same 12 px gap on stacked wrappers; stretch pairs to equal height | `B/crop-ins-card-gaps.png` |
| VA-054 ✓ | Insights | The time bucket still in progress is drawn as a collapse to zero | Every trend | new | Dash or omit the open bucket and label it "so far" | `B/ins-range-all-top.png` |
| VA-055 | Insights | Cohorts scroll inside a 384 px box that cuts the last row; "Show all 150" stays inside it | Insights, 1366 and 390 | new (keyboard part of prior B3 is fixed) | Show the 10 newest in full and page the rest | `B/crop-cohorts-clip.png` |
| VA-056 | Insights | Chart actions are uneven: a button beside a link, some charts without CSV, some without a table view | Insights | new | One shared action pair on every chart card | `B/ins-1366-chart-table.png` |
| VA-057 | Insights | Stray 16 px text among 13 px captions on the overview | Insights, 1366 | new | Set these to the small step | `B/crop-ins-events.png` |
| VA-058 | Insights | Legends list series that have no data and so no line | Discover, Understand and Index stage pages | new | Hide a series with no data in range and say so | `B/ins-discover-dark-hover.png` |
| VA-059 | Insights | Short links centred in 44 px touch boxes make ragged label edges | Insights, 390 | new | Keep the hit area, left-align the label | `B/crop-ins-390-label-indent.png` |
| VA-060 | Insights | Words change between the overview and stage pages ("95th percentile" and "p95"; "Searches with no results" and "Zero-result rate"; a section called "Drivers") | Insights | new | Use the overview's wording | `out/insights-serve@1366-light.png` |
| VA-061 | Insights | Understand's group and type bars are one colour and 1,284 px long; the overview colours the same bars by category | Insights, Understand | prior I20, partly fixed | Reuse the overview's bar component in two columns | `out/insights-understand@1366-light.png` |
| VA-062 | Discover | Discover and the alert detail list are scroll boxes inside a page that also scrolls; the last row is cut mid-row | Discover, alert detail, 1366 and 390 | new (same root as the Search list) | Size the list to the bottom of the window | `out/discover@1366-light.png` |
| VA-063 | Discover | Phone rows drop the type badge and composition bar; seeders are written three ways ("512 seeders", "↑ 512", "↑ —") | Discover, 390 | prior I3, fixed for time, size and seeders | Keep the type badge on phones; one seeders format | `B/disc-hover-crop.png` |
| VA-064 | Discover | The selected Discover tab turns bold and nudges its neighbours about 2 px | Discover tabs | new | Reserve the bold width | `B/disc-1366-driven.png` |
| VA-065 | Alerts | Alerts table: actions sit on two baselines; at 768 chips wrap inside themselves ("In the / app", "type:mov / ie"); the Paused badge is neutral on the list and amber on the detail page | Alerts, 768 and 1366 | new | Card layout below 1024 px; one baseline; one badge | `B/w768-sheet-a.png` |
| VA-066 | Alerts | Alert detail has no way back and a loose five-row header | Alert detail | prior I16, still open | An "Alerts / name" breadcrumb; status, channel and actions on one row | `out/alert-1@1366-light.png` |
| VA-067 | Alerts | Alert rows end in a second, unlabelled time; the "New since" band sits under the new rows; the feed address is relative with no Copy | Alert detail | new | Label the time; put New above and Earlier below; full address with Copy | `B/alert-2-top.png` |
| VA-068 | Insights | The stale banner ends "… 3 minutes ago ." and the full stop wraps onto its own line at 320 | Insights stage page, 320 and 768 | new | Remove the space before the full stop | `B/crop-stale-banner.png` |
| VA-069 | Logs | The "Local time" button changes its label to "UTC" and also fills as pressed, so its state is ambiguous | Logs | new | A two-segment control "Local | UTC" | `B/logs-1366-toggles-on.png` |
| VA-070 | Logs | The debug notice shows by default and offers no action | Logs | new | Default the level to Info; make the notice a link or the planned one-click action | `out/logs@1366-light.png` |
| VA-071 | Logs | "Load earlier" is disabled with no reason given | Logs | new | Hide it, or say why | `out/logs@1366-light.png` |
| VA-072 | Logs | Log rows expand on click but show no sign of it | Logs | new | Hover tint and a small disclosure chevron | `B/logs-1366-row-expanded.png` |
| VA-073 | Logs | "Help" (link), "Live" (status) and "Normal · Private" (link) share one style; on a phone the filter sheet is five ragged rows | Logs, 1366 and 390 | new | Make "Live" a status chip; a two-column filter grid on phones | `B/logs-390-driven.png` |
| VA-074 | Help | The Help index uses three widths and leaves the right half empty | Help, 1366 and 1920 | new | One 720 px column | `B/help@1366-light--c2.png` |
| VA-075 | Help | The Help index is a flat list with no keyboard or syntax guide; chapters are text only; the Alerts chapter says it doesn't exist yet | Help | new (plan gap against §10.14.1) | Group topics under task headings; add the two guides and pictures | `B/help-chapters-1366-sheet.png` |
| VA-076 | Help | Paths and commands in Help are set in the body font, not mono | Help chapters | new | Wrap them as code | `B/crop-help-problem-paths.png` |
| VA-077 | Help | The "?" term button trails its sentence and wraps onto a line of its own at 390 | Help, 390 | new | Bind it to the last word; give it a quiet outline | `B/help-390-driven.png` |
| VA-078 | Settings | Three different controls (radio list, segmented, checkbox or switch) for the same small choice | Crawler, Insights, Logging, Import, Appearance, Language, Notifications | new | Segmented control for description-free three-value choices; one "Show changed only" control | `C/settings-crawler@1366-light--0.png` |
| VA-079 | Settings | Dialog footers differ from dialog to dialog (Cancel style, button order, danger or primary); on phones dialogs run edge to edge | About 25 Settings dialogs | new | One footer component; 16 px side margins on phones | `C/dlg-filters-a.png` |
| VA-080 | Settings | The save bar's text touches its left edge; the bar has no radius; nothing marks which field is unsaved | Staged Settings screens | new | Pad the bar 16 px, card radius and border, mark staged fields | `C/savebar.png` |
| VA-081 | Settings | Settings navigation items don't react to hover | Settings navigation | new | Apply the hover tint | `C/nav-hover-keyboard@1366-light.png` |
| VA-082 | Themes | Field and control outlines fall under 3:1 against the page background in ten light themes, Riverstone included (2.79); the gate checks them on the card surface only. A switch that is on has the same empty track as one that is off | Controls that sit on the page background | new | Gate the field border against the page colour as well | `D/search-q-light-1.png` |
| VA-083 | Settings | Red is used where nothing is destroyed (a new empty client card's "Remove client"; six red "Turn off" buttons), and the Danger zone looks different on each screen | Integrations, Insights settings, Filters & Safety, Logging | prior U22, still open for the first item | Outline style for opening buttons, red only in the dialog; one Danger zone card | `C/client-add.png` |
| VA-084 | Settings | Trackers shows two "Advanced" disclosures in a row | Settings, Trackers | prior I18 remnant | Merge into one with its count | `C/trackers-adv-open.png` |
| VA-085 | Settings | "Saved. Undo" on Appearance pushes the page down about 16 px, including the control just clicked | Settings, Appearance | new | Reserve the line's height or use the toast region | `C/app-picked-dracula@1366-light.png` |
| VA-086 | Settings | Language: turning the "Automatic" switch off reveals a list whose first option is "Automatic" | Settings, Language & region | new | Keep one of the two controls | `C/language-auto-off.png` |
| VA-087 | Settings | Missing and misplaced spaces around the dot separator ("Not set up ·Set up", "Off· 0 enabled") | Settings Overview and About | prior P10, still open for About | Render the separator as its own spaced element | `C/settings@1366-light--0.png` |
| VA-088 | Settings | The "Send test" error is red text with no icon | Settings, Notifications | new | Use the field-error component | `C/dlg-send-test@1366-light.png` |
| VA-089 | Settings | About: the component list opens with an unlabelled empty box, and facts don't line up in columns | Settings, About | new (prior P13 partly fixed) | Label the box; a two-column definition list | `C/dlg-components@1366-light.png` |
| VA-090 | Settings | Theme editor: role labels collide with their fields ("Backgroun"), and the Light/Dark control stretches the full width | Appearance, custom theme editor, 1366 | new | Put each label above its field; size the control to its content | `C/editor-a.png` |
| VA-091 | Shell | The command palette's input jumps up and down as you type (y 288, 348, 438) | Command palette | new | Anchor the dialog's top at about 15% of the window | `D/shell-palette-set@1366-light.png` |
| VA-092 ✓ | Shell | The palette can't change the theme or search torrents, and opens on keyboard-only commands | Command palette | prior I12, partly open | Add "Change theme" and "Search torrents for …"; list Go to first | `D/shell-palette-theme@1366-light.png` |
| VA-093 | Shell | Icon-only top-bar controls have no tooltip, and the palette trigger is a bare "Ctrl+K" | Top bar | new | Tooltips; "Search · Ctrl+K" with a magnifier from 1024 px | `D/shell-hover-more@1366-light.png` |
| VA-094 | Shell | The skip link has no padding when it appears | First Tab on any page | new | Set the padding in the focus state | `D/shell-skiplink@1366-light.png` |
| VA-095 | Shell | The overflow menu lacks Backup and the Syntax guide, and barely separates from the page | Top bar overflow menu | prior P5, partly open | Add the two items; popover shadow and a minimum width | `D/c-more.png` |
| VA-096 | Shell | Four different looks for "this isn't here" (illustrated 404, plain text, the Settings overview, a wrapped heading) | Unknown routes under Help, Insights, Settings, Alerts | new | One state primitive | `D/err-insights-bogus@1366-light.png` |
| VA-097 | First run | Setup: the header jumps on the password step, and log commands break mid-word with no Copy | Setup steps 2 and 3 | new (prior U2 still there) | Top-align all steps; commands in a code block with Copy | `D/fr-setup-3-password@1366-light.png` |
| VA-098 | First run | Wizard option descriptions don't line up with their labels; body text is 13, 14 and 16 px on one step | Wizard: Rule packs, Blocklists, Updates | prior DR-a-21, still open | Indent descriptions to the label; 14 px body | `D/c-wz-b.png` |
| VA-099 | First run | Wizard wording and diagram: "Database mapping limit … memory mapped database pages" is jargon; the "How it works" diagram's labels shrink to about 9 px on a phone | Wizard: Storage, How it works | new | Move the mapping limit to Advanced; stack the diagram under 600 px | `D/wz-4-storage@1366-light.png` |
| VA-100 | Themes | Info looks like a warning in five themes (Ayu light and dark, Sepia dark, Sandstone light, Ember dark) | Info banner | new | Add a minimum info-to-warning distance to the compiler's gates | `D/c-th-more-crop.png` |
| VA-101 | Themes | Theme picker cards are outlined in each theme's field-border colour (Dracula's looks like an error), use a pill-shaped sample button, and run to about 1,900 px two-across | Appearance, theme picker | new | Neutral card outline; 8 px sample button; three columns from 1024 px | `D/picker@1366-light.png` |
| VA-102 | Search | At 320 the query field is 198 px with "Syntax" taking the rest, so the placeholder is cut | Search, 320 | new | Move Syntax under the field | `D/c-320-row.png` |
| VA-103 | Shell | Two hover colours in one bar (navigation links and the pill against Ctrl+K and the overflow button) | Top bar | new | Point the ghost button's hover at the hover token | `D/shell-hover-nav@1366-light.png` |
| VA-104 ✓ | Shell | Before the first click the bar is half empty and the pill says "Crawler status"; the real status arrives only after a pointer or key event | Top bar, untouched page | prior DR-a-04 and P5, still open | Load the pill on idle as well as on interaction | `D/shell-boot@1366-light.png` |
| VA-105 | Shell | The same count is written three ways ("2212", "2,212", "2.2K") in both languages | Pill, Search, Insights | prior P7, partly open | One number formatter | `D/c-zh-1.png` |
| VA-106 | Shell | Headings that receive focus from code show an input-style box | Wizard heading, drawer title | new | No visible ring on headings focused from code | `D/wz-1-network@1366-light.png` |

### 3.4 Notes (V4)

| Id | Area | Finding | Where | Status | Fix | Evidence |
|---|---|---|---|---|---|---|
| VA-107 ✓ | Method | Two of the lead's capture routes used the wrong parameters (Cards and the drawer); the reviewer drove both states instead | Capture scripts | note | Fixed in the committed scripts | `—` |
| VA-108 | Search | In the list beside the drawer, the first row loses seeders and age | Search with drawer | note | Covered by the row fixes | `A/r-02-drawer-resized-1366-light.png` |
| VA-109 | Search | While a filter is half typed the panel behind says "No torrents match" | Search | prior P10 remnant | Keep the previous results while refining | `A/q-05-autocomplete-active-1366.png` |
| VA-110 | Insights | The overview's order differs from §10.9 and differs again on phones | Insights | prior P14, a recorded runner decision | None | `B/insights@1366-light--t0.png` |
| VA-111 | Insights | Category colours on overview bars have no key; a single-series legend repeats the title | Insights | note | Add a key or drop the legend | `B/insights@1366-light--t3.png` |
| VA-112 | Alerts | "Create alert" leaves Alerts for Search with no hint that it will | Alerts | note | One line of hint on the Alerts page | `B/alerts-1366-create-bar.png` |
| VA-113 | Alerts | Delete dialog says "Its alerts are deleted." of an alert | Alerts | note | Say "Its matches are deleted." | `B/alerts-1366-delete.png` |
| VA-114 | Insights | Print fits one A4 page; the footer rule stops half-way across | Insights print | note | Full-width rule | `B/ins-print-794.png` |
| VA-115 | Insights | The Fetch trend's top axis tick (10) is below the data maximum (13) | Insights, Fetch | note | Round the axis up | `out/insights-fetch@1366-light.png` |
| VA-116 | Shell | The pill reads "Warming up" while Insights says "Running" (fixture has the crawler off) | Top bar | note; see the status pill finding | None | `B/w1920-sheet.png` |
| VA-117 | Settings | Filler purpose lines ("Manage general application settings."), repeated labels, and Outputs has no purpose line | General, Storage, Integrations, Outputs | note | Say what the screen is for in the user's terms | `C/settings-general@1366-light--0.png` |
| VA-118 ✓ | Settings | Logging preview lines break in the middle of a word ("[hi / dden]") | Settings, Logging | note | Break at spaces first | `C/ph-b.png` |
| VA-119 | Settings | Network & VPN is read-only with a banner; Updates offers "Pause automatic updates" while automatic installs are unavailable | Network, Updates | prior I18, U32 and DR-a-20, still open | Hide the pause buttons until automatic installs can run | `C/updates-adv.png` |
| VA-120 | Shell | The 404 block is neither on the gutter nor centred | Unknown route, 1366 | note | Centre it | `D/c-notfound.png` |
| VA-121 | Themes | Tokyo Night light sets all body text in blue, so everything reads as a link | Tokyo Night light | note; needs owner if the palette is to change | Owner's call | `D/tokyo.png` |
| VA-122 | Themes | Error red is close to the "software" data colour in about 20 themes (token analysis only; no screen shows both) | Themes | note | Add a distance gate if confirmed on a screen | `—` |
| VA-123 | Shell | Browser tab titles: 31 routes are just "Lodestar"; the 404 has no suffix | Tab titles | note | "Name · Lodestar" everywhere | `—` |
| VA-124 | Shell | The toast covers the drawer's file filter while it shows; the row whose drawer is open has no selected tint | Search with drawer | note | Offset the toast; tint the open row | `D/shell-toast@1366-light.png` |
| VA-125 | First run | The password strength hint is plain grey text | Setup step 3 | note | An icon or a three-step meter | `D/fr-setup-3-password-weak@1366-light.png` |

## 4. Opportunities

These are not defects. They are where the `ui-design-skills` and Lodestar 1's strengths suggest the UI could be clearer, each kept inside Lodestar 2's own tokens, fonts, radii and 24 themes.

What Lodestar 1 does well, from its three published screenshots: a centred landing with one large search field; one focused column about 1,000 px wide; four equal, labelled selects; result blocks with a prominent title, one meta line, match highlighting and an inline file list; a thick composition bar with an icon and percentage per segment; advanced filters staged in titled panels with Include / Ignore / Exclude and Cancel / Apply; toggles that name what they switch. `docs/architecture.md` already names several of these as strengths to keep.

| Id | Opportunity | Drawn from | Lodestar 2 today | How, inside the current design system | Owner |
|---|---|---|---|---|---|
| VO-01 | Make each result a readable object | Lodestar 1's result block; application-interface-design, layout-spacing | Title at 14 px in body ink, no line or space between results | Title at 16/24 in the primary ink, a divider token and hover surface between rows, the healthy seeder count tinted with the success ink; stays inside the 64 px row | — |
| VO-02 | Show why a result matched, and what is inside it | Lodestar 1's match highlighting and inline file list | No highlight anywhere; no files on any row or card | Highlight matched words with one highlight token (weight and surface, not colour alone); give Cards the first three files in mono with "+N more", which gives Cards a reason to exist | needs owner if it changes the row contract or budget (§10.12) |
| VO-03 | Let the composition bar carry its own labels | Lodestar 1's thick bar with icon and percentage per segment | A 64 × 8 px bar in rows and a 1,280 × 8 px bar on the detail page, text for the largest part only | Keep the small bar in rows; on the detail page, drawer and cards use a 16–20 px bar with icon and percentage in any segment of 15% or more | — |
| VO-04 | One centred shell container and one focused column | Lodestar 1's single column; layout-grids | Five right edges; at 2560 the right half is empty; values sit up to 1,300 px from labels | One centred container (reading and data widths); cap row content near 960 px; cap label–value lists at 480–720 px | — |
| VO-05 | A three-way filter control that says what it does | Lodestar 1's Include / Ignore / Exclude and staged filter panel | A checkbox and an unlabelled exclude icon 150 px away; "More filters" opens inline and makes the page 3,970 px tall | Keep the checkbox; label the exclude icon on hover, focus and always on touch; open "More filters" as a titled panel with the phone sheet's "Show N results" | — |
| VO-06 | A labelled, even control row | Lodestar 1's four equal labelled selects; component-geometry | A switch, two 16 px labels, two selects and two buttons, all different | Put the label inside each 32 px control ("Sort · Relevance"); one height, radius and text size | — |
| VO-07 | One plain count line | Lodestar 1's "About N results found" | The count, then a bordered 40 px "Index still growing" banner on every search | Fold the note into the count line as caption text; returns 48 px to results | — |
| VO-08 | A calm Search home | Lodestar 1's landing; minimalist-visual-style | A left-aligned 370 px text block with two thirds of the page empty | Centre the block with the brand mark, the tagline, the index count and three examples as buttons; flat background | — |
| VO-09 | One status row on Insights | dashboard-storytelling | Ten tiles before the first chart | Merge the stage strip into the status row: five tiles, each a stage with its number and time base | needs owner (§10.9 names both rows) |
| VO-10 | Crawler controls with a staged change | Lodestar 1's Cancel / Apply; application-interface-design | Intensity changes on one tap from a sticky bar (a reviewer mis-tapped it) | Move Pause and intensity into the Health tile and apply intensity with an explicit Apply | — |
| VO-11 | A shaded comparison and an honest last bucket | analytics-chart-selection | Two near-identical solid lines; today drawn as a collapse to zero | A filled band for the previous period; a dashed "so far" segment | — |
| VO-12 | One page header and one state screen | application-interface-design | Help in seven positions; four looks for a missing page; the offline message twice | Title, intro, actions and Help in fixed slots; every empty, missing and offline state through one component | — |
| VO-13 | The palette as the one "find anything" box | application-interface-design | Can't change the theme or search; opens on keyboard-only commands; a bare "Ctrl+K" trigger | Top-anchored, Go to and Settings first, "Change theme", a "Search torrents for …" fallback, a labelled trigger | — |
| VO-14 | Neutral chrome in every theme | minimalist-visual-style (colour only for meaning) | Accent-coloured field borders in 16 themes; info close to warning in five | Derive borders, dividers and hover from each theme's ink and page colours; keep accents for primary actions, focus and data | — |
| VO-15 | A status pill in plain words with its own symbol per state | iconography-ui | A pause symbol for Ready; three names for one state | "Working · 410 new this week", "Paused", "Needs attention", each with its own symbol | — |
| VO-16 | A compact stepper and a readable Legal Notice | layout-spacing, typography-ui | Twelve progress items in five rows; the notice at 13 px in a small scroll box | "Step 4 of 12" with one line at every width; a summary first with the full notice one click away and the action in view | needs owner for the Legal Notice (§2.38) |
| VO-17 | One dialog footer and one small-choice control | Lodestar 1's Cancel then Apply; component-geometry | Footers differ per dialog; three controls for the same small choice; on and off switches share one track | Quiet Cancel then the action, right-aligned, stacked on phones; segmented control for small choices; fill the switch track when on | — |
| VO-18 | A compact, self-scrolling Settings navigation with marked staged fields | component-geometry, application-interface-design | A 1,472 px navigation; "4 unsaved changes" with no mark on the fields | 32 px rows that fit about 900 px; a dot or rule beside each staged field | — |
| VO-19 | Filters & Safety rules as aligned rows | layout-grids | A column of six red buttons | Name, code, state and a quiet "Turn off" in columns | needs owner if the red buttons were a safety decision |
| VO-20 | Help by task, with pictures | github-docs; owner decision §2.14 | A flat list, text only, no keyboard or syntax guide | Group as Start, Find, Keep watch, Look after Lodestar; add the two guides and one annotated screenshot per chapter | — |
| VO-21 | Discover's other sections | §10.7 | Only "Newest", which duplicates Search sorted by date | Even one more section (Rising or Recently resolved) gives the page its own purpose | needs owner on timing |
| VO-22 | Composition and type on phone rows | Lodestar 1's bar under every result | Phone rows show time, size and seeders only | Keep the type badge and a slim composition bar at 390 | — |

## 5. Proposed changes to the plan

For the runner to place. Suggested as fix slices that feed `M8-DR` and the `G-v1-design` gate ("no blocking findings"), in this order.

| Package | What | Findings | Why this order |
|---|---|---|---|
| VP-1 | Result rows and lists: the inner scroll box, clipped phone and badge rows, row separation and hover, version rows, Compact titles | VA-001, VA-002, VA-003, VA-006, VA-007, VA-016, VA-062, VA-108 | Holds all three blocking findings; Search is the product's main screen |
| VP-2 | Overlay primitives: dark-mode backdrop, one dialog footer, phone dialog margins, the off-screen Cancel | VA-030, VA-025, VA-079, VA-091 | One token and one component fix every dialog |
| VP-3 | Shell frame: one centred container, one page header, one state screen, offline message | VA-036, VA-040, VA-096, VA-034, VA-013, VA-074, VA-120 | Finishes `X-page-frame`; prior I11 and L3 are still open |
| VP-4 | Theme compiler gates: neutral field border, border against the page colour, info against warning, disabled controls | VA-035, VA-082, VA-100, VA-031, VA-039, VA-101 | A gate change in one place fixes 46 themes; `G-v1-ui` runs all themes |
| VP-5 | Insights on narrow screens and chart craft | VA-017, VA-018, VA-019, VA-023, VA-054, VA-020, VA-021, VA-053 | The sticky bar caused a real mis-tap during this audit |
| VP-6 | Settings: self-scrolling navigation, hand-built screens through the generated primitives, find box index, source switch label, Overview rows, phone targets | VA-024, VA-026, VA-027, VA-028, VA-029, VA-032, VA-078, VA-083 | Prior I4, I11 and I12 are still open here |
| VP-7 | First run: Legal Notice step, compact stepper, setup commands, wizard alignment | VA-037, VA-038, VA-097, VA-098, VA-099 | The Legal Notice part waits for the owner (below) |
| VP-8 | Search assist, drawer, Table, Cards, Compare | VA-004, VA-005, VA-008, VA-009, VA-010, VA-011, VA-012, VA-014, VA-015 | Mostly open prior findings (U9, U16, I15, I19) |
| VP-9 | Status pill, palette, top bar | VA-033, VA-092, VA-093, VA-095, VA-104, VA-105 | Prior m5 I2, I12, P5, P7, DR-a-04 |
| VP-10 | The remaining polish and notes, batched by screen | all other V3 and V4 | After the above |

**One plan conflict to settle:** decision `2026-10-31-S-search-4` shows "Builder" and "Natural phrasing" only after focus; the later §10.4 text (plan r5) says Natural phrasing is "a visible, labelled button beside the bar, not a control that appears only on focus or hover". The build follows the older rule (VA-004).

**Decisions that are the owner's:**

1. The Legal Notice step (VA-037): may it become a short summary with the full notice one click away, with the checkbox always in view? (§2.38.)
2. Match highlighting and an inline file list on results (VO-02): it changes the row contract and the search response.
3. One status row on Insights (VO-09): §10.9 names both the stage strip and the status row.
4. Discover's other sections (VO-21): timing.
5. Tokyo Night light's blue body text (VA-121), and the red "Turn off" buttons on Filters & Safety (VO-19), if either was a deliberate choice.

## 6. Earlier review findings, rechecked

Ids are from `docs/review/2026-11-13-ui-ux/` (B, I, P, L, U, D), the M5 design review (m5) and `docs/review/v1/early/findings.md` (DR-a).

- **Fixed (confirmed on screen):** B1, B2, B3, B4, I1, I6, I9, I13, I14, I16 (detail sections), I17, I24, P1, P3, P4, P11, P12 (tab strip cue), U3, U4, U5, U15, U17, U18, U20, U25, U29, U30; m5 B3, B4, I3, I9, I10; DR-a-02, 03, 06, 09, 18, 22.
- **Partly fixed:** I3, I5, I10, I11, I12, I15, I18, I20, I25, P5, P7, P8, P10 (zero state), P12 (Verbosity), P13, U9, U16, U26, U27, U33; m5 I2, I4, I5, I8, P5; DR-a-11, DR-a-19.
- **Still open:** I4 (source switch label), I16 (alert detail back link), I19 (toolbar sizes), L3 (wide monitors), P9 (wizard list), P10 ("Off· 0 enabled"), U1, U2, U22, U24; m5 P8, P10; DR-a-04, 13, 14, 15, 17, 20, 21. P14 stays as a recorded runner decision. P17 is reversed (Security buttons are now all outline while Outputs' "Create key" is filled).
- **Not rechecked:** I21, I22, I23, L2, L4, L5, U6, U7, U19, D11; m5 B1, B2, B5, I7, P6, P9; DR-a-08, 10.

## 7. What is good and should be left alone

1. **Nothing overflows sideways and axe is clean** on every route at 320, 390, 768, 1366 and 1920, light and dark.
2. **Dark mode matches light** on all routes, and Chinese fits every control on the 20 screens checked.
3. **Text contrast holds in all 46 non-default themes** on the four screens captured.
4. **Facet state is shown four ways** (tick, weight, "Clear" link, chip in words); nothing depends on colour alone.
5. **The phone Filters sheet** stages changes behind one "Show N results" button with 44 px targets.
6. **The sign-in page** is the calmest screen in the product: one centred column, one field, one button.
7. **Insights numbers are honest:** every figure checked matches the API, gaps are drawn as gaps, unknowns show "—".
8. **Filter and blocklist dialogs lead with the consequence:** an effect table, a plain warning, then the password and a button that names the action.
9. **Leaving Settings with unsaved changes is safe:** Save, Discard or Keep editing, with the count.
10. **Keyboard flow through results and the drawer:** a clear focus ring, focus lands on the drawer title, Esc returns it to the row.

## 8. How it was done

- **Captures by the lead:** every route (64, including each Settings, Help and Insights sub-page) at 1366 light and dark, 390 light and dark, and 320, 768 and 1920 light, each with a full-page screenshot, an overflow and target probe and an axe run; 20 routes in Chinese; every control that opens a layer at 1366 light (260 menus, popovers, disclosures and dialogs); four screens in each of the 46 non-default themes. 912 screenshots, plus the reviewers' own.
- **Review by four reviewers,** one area each (Search, detail and Compare; Insights, Discover, Alerts, Logs and Help; Settings; shell, first run, themes, dark parity, Chinese and widths). Each read the captures, then drove the app to reach states the captures miss: hover, focus, validation, phone layers, about 25 Settings dialogs, the first-run flow on a second, unclaimed server, 2560 px.
- **Lead check:** the lead opened the screenshots behind all blocking findings and the top important ones (ticked in section 3).
- **Scripts:** `visual-scripts/` holds the four capture scripts and the contact-sheet tool. They use `lib.mjs` from `docs/review/2026-11-13-ui-ux/scripts/` and run the same way (that folder's README): build `web/`, start `lodestar serve --fixture /tmp/lodestar-fixture`, then `OUT=<folder> node vsweep.mjs`, `node vpopups.mjs` and `node vthemes.mjs`. Screenshots are not committed.

## 9. What was not checked

- **Native select lists** (Sort, View, log level): headless Chromium doesn't draw them. Their options were read from the page only.
- **States the fixture can't reach:** loading, refining and server-error states of Search and detail; Insights Paused, Starting and Error; a real disconnect and recovery; high-volume logs.
- **Anything after a save or a confirmed dialog:** "Saved · Undo" in the save bar, the restart banner, toasts other than success, the shown-once key, purge and delete results.
- **Sources consent flows** beyond the expanded card.
- **Themes beyond four screens at 1366:** Insights charts in the 46 themes, themes on phones, themes on Settings screens.
- **Dark mode at 320, 768, 1920 and 2560; Chinese on first run and on phones.**
- **Reduced motion, motion timing, 200% zoom, text spacing, forced colours, real print, a real touch device, a screen reader.**
- **Brand assets against §10.19** beyond what the screens show.

## 10. Changes made to the fixture server during the audit

The fixture server is a throwaway copy in a temporary folder, with the crawler off. Three things were saved on it by reviewers and are recorded here for completeness:

1. A touch tap landed on "Aggressive" because the sticky Insights bar covered the chart (VA-017). It was set back to "Balanced" and confirmed through the API.
2. A script clicked "Check and notify" on Settings → Updates, which applies at once. It was set back to Off and reset to default, and confirmed through the API. No update check ran.
3. "Group versions" was toggled on Search, which the app stores as a preference.

Nothing was confirmed, deleted or purged. Nothing in the repository was changed.
