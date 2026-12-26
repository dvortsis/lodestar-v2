# Design review of the 1.0 UI (M8-DR)

The second half of the 1.0 design review. The first is [`early/`](early) (M8-DR-a, 2026-12-05). In between, the [visual audit of 2026-12-22](../../reviews/2026-12-22-comprehensive-audit/VISUAL_AUDIT.md) looked at every screen at `21a5b2c9`. This part checks what changed since, and what neither covered. It changes no product code.

## The result

- **Reviewed:** `main` at `9b9d403fa`, 2026-12-26, on the server's fixture data unless the plan says simulated or real.
- **Four findings had to be in 1.0:** X-dr-must-a fixes them and records them.
- **20 small findings and two choices:** all placed in 1.0, in X-dr-small-a and X-dr-small-b. They're listed with what fixes them, and with what waits for 1.1, in the gate's evidence, `docs/gates/v1/design/README.md` (it comes with X-dr-small-b).
- **One found by running the server without the DHT:** a node with nothing to save was called stalled. X-idle-not-stalled fixed it.
- **Automatic checks:** no page scrolled sideways. axe found nothing in English and three things in Chinese.

| What | Captures | Looked at by eye |
|---|---|---|
| Every screen in Riverstone, light and dark, 8 widths | 1,070 | light and dark at 390 and 1440 px in full, the other widths on contact sheets |
| Every screen at 8 widths, each in one of the other 23 families | 536 | samples at 390, 1366 and 1920 px |
| All 46 other themes: Search, a torrent, Insights and Appearance at 390 px, Insights and its five stages at 1366 px | 460 | all |
| Pop-ups in Riverstone: 390 px light, 1366 px light and dark | 887 | all, but for row menus and folds that repeat in dark |
| Setup and Welcome, light and dark, 8 widths | 192 | all |
| Workers, two real processes, light and dark, 8 widths | 64 | all |
| Chinese, 390 and 1366 px | 134 | all |
| Loading, errors, no answer, paused, Companions, Updates, a form | the plan's states | all |
| Keyboard, 200% zoom, text spacing, forced colours, less motion, print | main screens | all |

Pop-ups weren't captured at 320 px, in Chinese, or in themes other than Riverstone.

### Looked for and not found
- The Builder's words out of line with its field, at 320, 390, 768, 1366 and 1920 px.
- The menu in the bar jumping while tabbing, at 768, 1024, 1366 and 1920 px. A status that changes to a longer text at that moment wasn't tried.
- Discover's failed page out of view after End, at 1366 px.

### Not checked
- A real Windows or Unraid installation, a real update, a real crawl.
- A real phone, Safari and Firefox: everything ran in Chromium.
- A screen reader: names and roles were read from the page, not heard.
- The Chinese by a native reader.
- The fixes themselves: each slice has its own tests, and G-v1-design looks at the release candidate.

## The plan

"8" is 320, 390, 768, 1024, 1366, 1440, 1920 and 2560 px. "L D T" is Riverstone light, Riverstone dark and one of the other 23 families per screen, in rotation.

| # | Screens | States | Widths | Themes | Script |
|---|---|---|---|---|---|
| 1 | Search results | List, Compact, Cards, versions, the end, next page | 8 | L D T | `sweep` `ONLY='^search'`, `popups` |
| 2 | Search, Table view | the end line, Load more, sideways scroll | 8 | L D T | `sweep` `ONLY='^search-table'` |
| 3 | Search, the line above the rows | growing, rebuilding, just started | 320, 390, 1440 | L D | `states` `STATE='^search-(growing\|rebuilding\|cold)'`, **simulated** |
| 4 | Search and detail | loading, error, no answer, Retry | 390, 1366 | L D | `states` `STATE='^(search\|detail)-(loading\|error\|dropped)'`, **simulated** |
| 5 | Query bar | a pattern search, a bad query, suggestions, Builder, Natural phrasing | 8 | L D T | `sweep` `ONLY='^search-(pattern\|badq)'`, `popups` `ONLY='^search'` |
| 6 | Detail beside the list, Files tab | a flagged match | 768 to 2560 | L D | `sweep` `ONLY='^(search-drawer\|detail)'`, by hand for the match |
| 7 | Discover, an alert | list, end | 8 | L D T | `sweep` `ONLY='^(discover\|alert)'` |
| 8 | Every dialog, sheet and menu, the palette | open, a message over it, after confirming | 320, 390, 1366 | L D, one dark theme per family for the backdrop | `popups`, also `DEEP=1` and `CELL='1366:nord-dark'` |
| 9 | Setup, Legal Notice, sign-in, Welcome | summary, full text, a session that ends on the notice | 8 | L D T, and Chinese at 390 and 1366 | `early/scripts/flow-wizard-widths.mjs`, `sweep` `ONLY='^(login\|welcome)'` |
| 10 | Insights, every stage | a week of data | 8 | L D T | `sweep` `ONLY='^insights'` |
| 11 | Insights | paused, VPN down, loading, error; the server lost and back | 390, 1366 | L D | `states` `STATE='^insights'`, `flows` `FLOW=lost`, **simulated** |
| 12 | Insights charts | a week of data | 1366 | all 46 others | `themes` `KEY=insights,insights-discover,insights-fetch,insights-understand,insights-index,insights-serve` |
| 13 | Workers and the status pill | none, online, offline, after a revoke | 8 | L D | `workers.sh`, **real** processes |
| 14 | Companions | off, none, healthy, needs attention | 8 | L D T | `sweep` `ONLY='companions'` for off, `states` `STATE='^companions'` for the rest, **simulated** |
| 15 | Updates | a version waiting, paused, refused, can't save, check failed, installing | 8 | L D T | `sweep` `ONLY='^settings-updates'` on the `updates-on` server, `states` `STATE='^updates'`, **simulated** |
| 16 | Filters, Blocklists, Overview, Sources, Logging, Network | new notices and texts; Sources' consent | 320, 390, 1366, 1920 | L D, and Chinese at 390 | `sweep` with those `CELLS`, `popups` |
| 17 | Settings, any one form | unsaved, saved with Undo, the restart notice, a key shown once | 390, 1366 | L D | `flows` `FLOW='save\|restart\|key'` |
| 18 | Search, detail, Insights, Settings | default | 390 | all 46 others | `themes` `WIDTH=390` |
| 19 | Every route | default | 8 | L D T | `sweep`; by eye at 390 and 1440 px, light and dark |
| 20 | Main screens | 200% zoom, text spacing, forced colours, reduced motion, print | 1366 | L D | `access` |

- **By eye or by script:** every capture goes through axe, overflow, clipped text and target sizes. Rows 1 to 18 are also looked at by eye.
- **Simulated** states are answered in the browser with made-up data; nothing on the server changes. Findings from them say so. No companion is downloaded or started, no real release list is read, and no real crawl runs.
- A script that can't show the state it was asked for prints `NOT REACHED` or `FAILED` and ends with an error. Those captures aren't used.

## How to repeat it

The scripts are in [`scripts/`](scripts); each names the one it comes from. They have no built-in server, folder or output, and stop when a variable is missing.

```sh
(cd web && npm ci && npm run build) && cargo build --release -p lodestar
# FIX1, FIX2, FIX3: new, empty folders the server's user can enter. BIND1 to BIND3: loopback address:port pairs.
export LODESTAR_FIXTURE_PASSWORD='correct horse battery'
LODESTAR_HTTP_BIND=$BIND1 ./target/release/lodestar serve --fixture "$FIX1" &                               # every read
LODESTAR_HTTP_BIND=$BIND2 ./target/release/lodestar serve --fixture "$FIX2" &                               # flows.mjs, which saves
LODESTAR_HTTP_BIND=$BIND3 ./target/release/lodestar serve --fixture "$FIX3" --fixture-variant updates-on &  # Updates
cd docs/review/v1/scripts
export PW_CHROMIUM_PATH=/opt/pw-browsers/chromium OUT=<a folder outside the repository>
BASE=http://$BIND1 FIXDIR=$FIX1 node sweep.mjs
BASE=http://$BIND1 FIXDIR=$FIX1 CELL=390:dark node popups.mjs
BASE=http://$BIND1 FIXDIR=$FIX1 WIDTH=390 node themes.mjs
BASE=http://$BIND1 FIXDIR=$FIX1 node states.mjs            # STATE='^updates' with BIND3 and FIX3
BASE=http://$BIND1 FIXDIR=$FIX1 node access.mjs
BASE=http://$BIND2 FIXDIR=$FIX2 node flows.mjs
LODESTAR=$PWD/../../../../target/release/lodestar DATA=<a new folder> ./workers.sh
```

- `sheets.py "$OUT" '@390-light$' '@1440-dark$'` puts the captures on contact sheets that can still be read: phones at full size, tall pages over several tiles, a red caption where a check found something. The by-eye pass uses these first.
- `sweep.mjs` is about 1,700 captures, 2.6 s each. It skips what `OUT` already has, so several can run side by side with different `CELLS`.
- `CELLS='390:light:zh'` shows a cell in Chinese.
- `workers.sh` needs root. It runs the server, two workers and the browser in a network namespace that has only loopback, so nothing can leave the computer.

## Findings of the visual audit that are someone else's

So that they aren't proposed again (runner, 2026-12-25). One comes back as a new finding only if it hides something, says something wrong, or stops a keyboard, screen reader or phone user.

| Findings | Where |
|---|---|
| VA-005 | done in #1664 |
| VA-013 | X-va-page-frame part 3, which may land after this review |
| VA-034, VA-036, VA-040, VA-066 | X-va-page-frame (#1749 and part 2) |
| VA-014, VA-015, VA-033, VA-067, VA-094, VA-113, and "1 changes apply after a restart" with every count like it | X-va-small-marks |
| VA-004, VA-012 | X-va-search-bar-open |
| VA-038 | #1752 |
| VA-022, VO-02, VO-09, VO-19, VO-21, VA-121 | the owner's; only listed |
| VA-008, VA-009, VA-010, VA-011, and every other open V3 and V4 finding | 1.1 |
