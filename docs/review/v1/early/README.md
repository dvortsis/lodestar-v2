# Design review of the 1.0 UI, early part (M8-DR-a)

The first half of the 1.0 design review: the screens the runner named as final on 2026-12-05. M8-DR covers the rest (the query bar, Workers and the fleet states, and the crawl-interface field) and then re-checks these screens. It records findings for the runner to turn into X-* slices. It changes no product code.

| File | What it holds |
|---|---|
| [`findings.md`](findings.md) | Each finding with its severity, screen, width or theme, the rule it breaks and a suggested fix. Also the status of each earlier finding on the in-scope screens |
| [`scripts/`](scripts) | The capture and measurement scripts. Most are copies of the 2026-11-13 review's scripts; each copy's header names its original and what changed |
| [`images/`](images) | Three crops that show the blocking findings |

## What was reviewed

- **Commit:** `main` at `a5d73ef066ab1d5d57a50584f60bf0cc9fee2073`. The web UI was built from it and embedded in a release build of the server.
- **Data:** the server's own fixture data (`lodestar serve --fixture`), not the OpenAPI mock. Three servers ran:
  - the standard fixture, signed in;
  - an unclaimed fixture, for Setup and the wizard;
  - the `updates-on` fixture variant, for Updates with a release available.
- **Widths:** 320, 390, 768, 1024, 1366, 1440, 1920 and 2560 px. Below 700 px the scripts emulate a touch screen (`hasTouch`, `pointer: coarse`), as a phone would report.
- **Themes:** at every width, Riverstone light, Riverstone dark and a theme cell. In the theme cell each route gets the next of the other 23 families, alternating light and dark, so every family appears on several screens and at several widths.
- **Screens (49 routes × 24 cells = 1,176 captures):**
  - Login, Welcome, and Setup with every wizard step (another 96 captures: 12 steps × 8 widths);
  - Search: results, browse, compact, no results, a bad query, the empty state, and the results drawer (everything on `/search` except the query bar);
  - the torrent detail page (a single file, a pack, a missing torrent) and Compare;
  - Discover;
  - Alerts and an alert;
  - Insights and the Discover, Fetch, Understand, Index and Serve stages;
  - Logs;
  - Help and a help page;
  - Settings: the overview and all 23 sections the app lists, apart from Workers;
  - Updates and Companions on the `updates-on` server (another 48 captures: 2 screens × 24 cells).
- **Checks on every capture:** a full-page screenshot, axe (WCAG 2.2 AA plus best practice), horizontal overflow, elements that stick out of the viewport, clipped text, targets under 24 px, text under 12 px, console errors and failed requests, and which theme was applied.
- **Other checks:**
  - `measure.mjs` at 1366 and 390 px: spacing against the ramp, radii, control heights, type, icons and motion;
  - WCAG 1.4.12 text spacing on 17 screens;
  - touch targets under 44 px at 390 px;
  - the drawer at 768 to 2560 px;
  - the status pill over time;
  - the live log's height at narrow widths.
- **Numbers (`analytics-validation`):**
  - Insights: the overview strip against the stage pages, the funnel's percentages, the loss reasons against the Lost tile, and the Searchable total against its parts;
  - Search and Discover: the result count against the API's `total`, against `hidden=true`, and against the index banner.
- **By eye:** every in-scope screen at 320 and 1366 px, and the screens with findings at every width. The theme cells were checked by axe for contrast and looked at in samples.

## How to repeat it

From the repository root:

```sh
# FIX1, FIX2, FIX3: three new, empty folders the server's user can enter (chmod 0755, owned by the server's user)
# BIND1, BIND2, BIND3: three loopback address:port pairs; BASE1 = http://$BIND1, and so on
(cd web && npm ci && npm run build)
cargo build --release -p lodestar
LODESTAR_HTTP_BIND=$BIND1 LODESTAR_FIXTURE_PASSWORD='correct horse battery' \
  ./target/release/lodestar serve --fixture "$FIX1" &
LODESTAR_HTTP_BIND=$BIND2 ./target/release/lodestar serve --fixture "$FIX2" &
LODESTAR_HTTP_BIND=$BIND3 LODESTAR_FIXTURE_PASSWORD='correct horse battery' \
  ./target/release/lodestar serve --fixture "$FIX3" --fixture-variant updates-on &
cd docs/review/v1/early/scripts
export PW_CHROMIUM_PATH=/opt/pw-browsers/chromium OUT=<a folder outside the repository>
BASE=$BASE1 FIXDIR=$FIX1 node sweep.mjs              # every route × 24 cells
BASE=$BASE3 FIXDIR=$FIX3 ONLY='^settings-(updates|companions)$' node sweep.mjs
BASE=$BASE2 TOKEN=<setup token from the second server's log> node flow-wizard-widths.mjs
BASE=$BASE1 FIXDIR=$FIX1 node measure.mjs   # likewise check-zoom-and-text-spacing.mjs, flow-touch-targets.mjs
```

The server refuses a data folder its user can't enter, so a folder inside a private home or scratch folder won't work. The scripts have no built-in server address, fixture folder or output folder: `BASE`, `FIXDIR` (where a script reads `fixture.json`), `OUT` and `PW_CHROMIUM_PATH` must be set, and a script stops if one is missing.

`sweep.mjs` takes the same variables as the original (`BASE`, `PASSWORD`, `FIXDIR`, `OUT`, `CELLS`, `ONLY`, `FORCE`; the first, third and fourth now required), plus these:

| Variable | Default | Meaning |
|---|---|---|
| `CELLS` | the eight widths × `light`, `dark`, `theme` | e.g. `CELLS='320:theme,1366:dark'` |
| `THEME_OFFSET` | `0` | Moves the theme rotation along, so a second run shows other families on each screen |
| `HELP_ALL` | unset | `1` captures every help page instead of the first |
| `NETIDLE` | unset | `1` also waits for network idle. The app keeps a live connection open, so this mostly runs to its 10 s deadline |

Changes from the 2026-11-13 scripts:

- **Waits:** every wait is a condition with a deadline of at least 10 s: no API request in flight (the live event stream aside), fonts loaded and no DOM change for 300 ms (`lib.mjs` `settle`), or `until()` for a named condition. A page that doesn't settle is logged with the condition that failed, and `sweep.mjs` records it per capture. There are no fixed sleeps. In the final run every capture settled except `/logs` (at 320 px and from 1024 px up; a later spot check also missed it at 390 px), where the live log keeps changing the page: those captures were taken at the 10 s deadline.
- **Themes:** `context()` takes a theme id. It writes the cache the pre-paint script reads (`{mode, light|dark: {id, vars}}`). Signed in, the server's preferences choose the family, so a theme cell also answers the browser's read of `/api/v1/settings/preferences` with that family, as if the user had picked it in Appearance. Nothing on the server changes.
- **Routes:** the settings sections and help pages are read from the app, so the list follows `main`. Workers is left out.
- **Sign-in (2026-12-23):** `signIn()` gives a starting state for the browser: the session cookie and the page's own value (`lodestar.page`), which a session needs since X-sec-SD-01-b. Servers without the value work too.
- **Fixture data:** torrent hashes are read from `fixture.json`.
- **The wizard:** `flow-wizard-widths.mjs` is new. The setup token check is rate-limited, so Setup is captured by resizing one page per pointer type, not by reloading per width.

Not copied: `flow-moderate-user-*`, `check-server-stop-*` and `check-session-end-*` (journeys and session handling, not screens in this scope), and `tile.py`.

## What wasn't checked

- **States the fixture data can't reach.** Nothing was faked: no fixture or web edits.
  - **Companions with a companion in use:** on every fixture server the API answers 503 and the screen says "Companions are switched off in this copy of Lodestar". Only that notice was reviewed.
  - **Updates installing, failed or rolled back:** the `updates-on` variant offers a release and never installs. "Install automatically" is unavailable there. Checked: "0.6.0 available · Waits for you", release notes, Skip this version, the pause buttons, and the plain fixture's "never checks" notice.
  - **Insights with a running crawler:** the fixture crawler isn't running (DHT off), so live charts and the pill's Crawling state weren't seen. The stored seven days of history were checked.
  - **Notifications actually sent, a working download client, Torznab clients:** only the forms and their empty states were reviewed.
  - **Network & VPN:** read-only on the fixture (values set by environment variables).
- **Out of scope** (M8-DR): the query bar, the Workers screen and the fleet states, the crawl-interface field, and Track U work merged after `a5d73ef0`.
- **Interaction flows.** The copied `flow-desktop-search`, `flow-phone`, `flow-drawer-and-focus` and `flow-settings-auth-locale` scripts ran. Their old row selectors (`[role=row]`) and view controls no longer match the app, so several steps didn't run. The drawer, the overflow menu, sign-out, zero-result rescue and the signed-out redirect were checked by separate scripts instead (recorded in `findings.md`). Fixing those flows to match today's markup is M8-DR's job, or a later `X-ui-checks` slice's.
- **Other gaps:**
  - 200% zoom (the copied check runs only the text-spacing pass);
  - `zh-CN` at every width;
  - real touch devices;
  - screen readers other than what axe inspects.
