# Web end-to-end harness

Playwright + axe + an OpenAPI mock, plus Lighthouse CI. Architecture §10.17; budgets §10.1.
Chromium only. Locally it is the preinstalled one in `/opt/pw-browsers`: **never run `playwright install`**. CI runs in the pinned Playwright container, which ships the browser. Locally, snapshot tests have no valid baselines (see Snapshots): use `--ignore-snapshots` for everything else.

**Port:** the preview server uses port 4173, and the docs captures use 8090, Lodestar's own. Set `PW_PORT=<port>` to use another, so parallel worktrees don't reach each other's servers; the preview runs with `--strictPort`, so a busy port fails instead of moving. **One run per checkout:** Vite refuses a second preview or build in the same folder, whatever its port ("Found another Vite preview process"), so run two at once from two worktrees.

**A second worktree** needs its own `node_modules` (`npm ci`), not a link to another's. `npm run assets` keeps its marker in there, so with a shared one it says "up to date" and makes no pictures in the new worktree. Every test that expects an illustration then fails.

**Cloud sessions:** the preinstalled Chromium is a different build from the one `@playwright/test` pins, so point Playwright at it with `PW_CHROMIUM_PATH` (no symlink folder, no `PLAYWRIGHT_BROWSERS_PATH`):

```sh
PW_CHROMIUM_PATH=/opt/pw-browsers/chromium npx playwright test e2e/boot-shell.routes.test.ts --project=core
```

CI never sets it, so CI's browser and screenshots are unchanged. Local screenshots are not authoritative: they can differ from the baselines on this build; CI's are.

**CI's Chromium is older (141) than a cloud session's (159 on 2026-12-25), and a failed part differs between them:** after an `import()` that failed, 141 never asks for that file again until a reload, and 159 fetches it on the next try. Test what holds in both: the page says so, and a reload brings it back.

## Projects

Filter with `--project=<name>` (globs work). Every project starts the web server from `playwright.config.ts` (`npm run build && npm run preview`, cold ~73 s on CI, so its timeout is 180 s; an already-running server on the port is reused locally).

| Project                   | Runs                                                                                                                                                                                                                    | Script                                  |
| ------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------- |
| `core`                    | `routes`, `tokens`, `harness` (mock, rotation, keyboard guard self-tests), `theme-gate`                                                                                                                                 | `npm run e2e:core`                      |
| `bp<w>-<theme>-<density>` | `smoke.test.ts` and `states.test.ts` (one test per illustrated state) at widths 320, 390, 768, 1024, 1366, 1920, 2560 × Riverstone light/dark × comfortable/compact (28 projects), e.g. `bp768-riverstone-dark-compact` | `npm run e2e:matrix`                    |
| `sample-<theme-id>`       | the same smoke at 1366 for a rotating 6 non-Riverstone themes                                                                                                                                                           | `npm run e2e:sample`                    |
| `reduced-motion`          | smoke + the motion-token test under `prefers-reduced-motion: reduce`                                                                                                                                                    | `npm run e2e:motion`                    |
| `keyboard-only`           | `*.keyboard.test.ts`                                                                                                                                                                                                    | `npm run e2e:keyboard`                  |
| `fixture-writes`          | the `*.fixture.test.ts` specs that change server state (`filters-flows`, `settings-form`). `fixture` depends on it, so `--project=fixture` runs it first                                                                | `npx playwright test --project=fixture` |
| `fixture`                 | the other `*.fixture.test.ts` specs against a real `lodestar serve --fixture` server, not the mock. Opt-in (`--project=fixture` or `E2E_FIXTURE=1`); nightly in CI                                                      | `npx playwright test --project=fixture` |
| `all-themes`              | axe on every route in all 48 themes, plus the 46-theme baselines. Opt-in (`--project=all-themes` or `E2E_ALL_THEMES=1`); nightly in CI                                                                                  | `npm run e2e:all-themes`                |

`npx playwright test` runs everything except `all-themes` and `fixture`.

**Every spec must run in some project.** `playwright.config.ts` fails at load when a spec under `e2e/` (any `*.spec.*` or `*.test.*` file, which is what Playwright would pick up) is run by no project: `testMatch` must match it and `testIgnore` must not. Opt-in projects (`fixture-writes`, `fixture`, `docs`, `all-themes`) count. It also fails when a spec that reads `E2E_FIXTURE_URL` would run in any project other than `fixture` or `fixture-writes`, so a real-server spec must be named `*.fixture.test.ts`. The check reads the same project list Playwright runs (`scripts/e2e-spec-guard.ts`, tested in `scripts/e2e-spec-guard.test.ts`). An untracked spec that fits no project therefore fails every local run until you name or remove it. Do not name a real-server spec `*.fixture.routes.test.ts`: it would match `core`, skip silently and never run. Specs that mock the API with a "fixture" module (such as `settings-smoke-fixture.routes.test.ts`) are mock specs and belong in `core`.

**Running `fixture` locally.** The specs skip unless `E2E_FIXTURE_URL` is set (and, for most, `E2E_FIXTURE_PASSWORD`). Start the fixture backend (bench/README.md "Fixture backend") on a private port, then point the specs at it:

```sh
npm run build
LODESTAR_HTTP_BIND=127.0.0.1:8291 LODESTAR_FIXTURE_PASSWORD='correct horse battery' \
  cargo run -p lodestar -- serve --fixture /tmp/lodestar-fixture &
E2E_FIXTURE=1 E2E_FIXTURE_URL=http://127.0.0.1:8291 E2E_FIXTURE_DIR=/tmp/lodestar-fixture \
  E2E_FIXTURE_PASSWORD='correct horse battery' LODESTAR_FIXTURE_PASSWORD='correct horse battery' \
  npx playwright test --project=fixture
```

**In CI** the `fixture` job in `e2e.yml` runs nightly and on manual dispatch (Actions → E2E → Run workflow, on any branch; leave `update_snapshots` off), and on a same-repo PR carrying the marker file, to regenerate its baselines (see "Updating snapshots"). It is not a pull-request check and not part of `ci-ok`. A `fixture-build` job builds the release binary (UI embedded) on `ubuntu-latest`; the Playwright container downloads it, starts it on `127.0.0.1:8291`, waits up to 120 s for `/healthz`, and runs this project with `E2E_FIXTURE=1` set (the workers need it to find the project). A failure uploads `playwright-report-fixture` with the server log.

The project's `globalSetup` (`support/fixture-session.ts`) signs in once, because the server limits logins to a burst of 5; specs reuse that session (`FIXTURE_STATE`, `fixtureSignIn()`) and must not log in themselves, except the one real login through the form in `filters-flows.fixture.test.ts`. A request a spec sends itself (`page.request`) adds `headers: fixtureHeaders()`. `session.fixture.test.ts` is apart: it starts servers of its own from the binary `E2E_FIXTURE_BIN` names, and skips without it. The session file lives in `test-results/.auth/` (gitignored). The limiter's burst is 5 and a run spends 4, so two runs within about a minute can get a 429 in the setup; wait and retry. Specs that change server state (`filters-flows`, `settings-form`) are the `fixture-writes` project, which `fixture` depends on, so they never run beside a read. If a `fixture-writes` spec fails, the `fixture` specs are reported as "did not run" (a project does not start when its dependency fails): read the first failure, not the count.

Set `E2E_FIXTURE=1` as well as `--project=fixture`: the workers re-read the config without the command line, so without it they report `Project "fixture-writes" not found`. Name the project exactly; a glob does not select it. Each spec's header names the variables it reads. Playwright still starts the preview server from `playwright.config.ts` (an already-running one on the port is reused); the fixture specs never use it.

**Rotating sample.** `sampleThemes(seed)` (`support/themes.ts`) takes the 46 non-Riverstone themes, permutes them with a coprime stride and returns a 6-wide window that moves by 6 each run. The seed is `GITHUB_RUN_NUMBER`, or the day number locally. Eight consecutive runs cover every theme.

**Theme and density are applied the way the app applies them.** Theme: the `lodestar.theme` localStorage key (`{ mode, light|dark: { id, vars } }`) that the pre-paint script in `app.html` reads, written by an init script before the page loads. Riverstone stores only the mode. Density: the `density` URL parameter (§10.3), added by the `go(path)` fixture. Do not inject CSS or set attributes by hand.

## Writing a test

Import `test`/`expect` from `./support/test` (not `@playwright/test`) to get the fixtures:

- `themeId`, `colorMode`, `density`, `motion`: per-project options. Override per file or `describe` with `test.use({ themeId: 'nord-dark', colorMode: 'dark' })`.
- `go(path)`: `page.goto` with the project's density in the URL.
- `mock`: the OpenAPI mock (below). It is installed for **every** test, so an unmocked `/api/v1` call fails the test.
- `kbd`: the keyboard-only guard (below).

Helpers: `animationsEnded(page)` (`a11y.ts`, waits until nothing is fading or moving; call it before you measure something that slides in), `expectNoA11yViolations(page, opts)` (`a11y.ts`, WCAG 2.2 AA, waits until nothing is fading or moving, prints rule, targets and help URL) and `expectPageSnapshot(page, name)` (`snapshot.ts`, full page, fonts ready, animations frozen).

**In any snapshot spec, call `freezeClock(page)` (`snapshot.ts`) before `go()`.** Relative times ("Seen 2 years ago", "last week") are computed from the clock, so with the real one a baseline goes stale as the calendar moves: on 2026-11-06 the Insights bar went from "last week" to "2 weeks ago" and the baselines failed with no code change.

New routes: add an entry to `support/routes.ts` (flag `key` / `densityAware` per the snapshot policy; `mock` for the requests it makes on load); the smoke matrix then covers it everywhere. `coverage.test.ts` annotates any route under `src/routes` that is missing.

## The OpenAPI mock

`mock/openapi-mock.ts` intercepts `/api/v1/**`, matches the request to an operation in `src/lib/api/openapi.json` (method + path template, static segments before `{params}`) and answers with that operation's documented example (`example`/`examples` on the JSON response, or on its schema). A test overrides any operation with data typed from `schema.d.ts`:

```ts
test('search shows results', async ({ page, mock, go }) => {
	mock.on('searchGet', {
		canonical: 'ubuntu',
		hits: [],
		limit: 50,
		offset: 0,
		stemmed: false,
		took_ms: 1,
		total: 0
	}); // typed as SearchResponse
	mock.on('getAuthStatus', { logged_in: true, notice_required: false, setup_required: false });
	mock.on('getTorrent', (request) => ({ status: 200, body: fixtureFor(request.url()) }));
	mock.error('searchGet', 400, 'unknown_sort', 'Unknown sort', { field: 'sort' }); // error envelope
	await go('/search?q=ubuntu');
	expect(mock.calls('searchGet')).toHaveLength(1);
});
```

`openapi.json` has no examples yet, so today every operation a route calls needs a `mock.on` (per route: `mock` in its `RouteCase`). Once the utoipa schemas carry `example`s the mock answers from them with no test code. A request that matches no operation, or an operation with neither example nor override, gets a `501` error envelope and **fails the test at teardown**, naming the operation. When the fixture server (`lodestar serve --fixture`, B16) exists, point `baseURL` at it and drop the mock.

## Snapshots

Baselines are Linux PNGs (`*-linux.png`) next to the specs (`smoke.test.ts-snapshots/`, `tokens.test.ts-snapshots/`, `theme-snapshots/`). They are **generated in CI**, in the pinned `mcr.microsoft.com/playwright:v1.56.1-noble` container that `e2e.yml` runs every job in. Never commit PNGs generated on a laptop or in a cloud session: text rasterisation differs and the diffs fail in CI. Pixel tolerance is 0.001 of the image.

### Snapshot policy

PNGs live in git (no LFS), so only key screens get baselines:

- **Matrix projects** (7 breakpoints × Riverstone light/dark): axe and a render check on every route; a baseline for routes flagged `key` in `support/routes.ts` (search, welcome, settings, torrent). At 1920 and 2560 the shot is the viewport, not the full page.
- **Compact** projects: baselines only for routes flagged `densityAware` (search); axe and a render check elsewhere.
- **Theme set**: all 46 non-Riverstone themes × key screens at 1366 (`theme-snapshots/<route>--<theme-id>-linux.png`). A PR run (`sample-*`) checks the rotating 6; the nightly `all-themes` project checks all 46. Riverstone's baselines are the matrix's.
- **Reduced motion**: the motion-token test and axe, no baselines (its pixels equal Riverstone light's).

A new key screen, or a new theme, needs its baselines generated (below).

### Updating snapshots

After an intended visual change, a new key route or a new theme:

1. Add an empty marker file `web/e2e/.update-snapshots` and push. The **E2E** run then executes `playwright test --update-snapshots` (with `all-themes`, so the whole 46-theme set), passes, and uploads every baseline as the `snapshot-baselines` artifact. This run is one job, not three parts.
2. On a PR from a branch in this repository, the **commit regenerated baselines** job commits the new baselines to the PR branch for you. Pull them (`git pull --no-rebase`), review the PNG diffs, delete the marker file and push. That push runs CI again, because commits made by the workflow itself start no new runs, and the run compares against the new baselines.

   On a PR from a fork, the job doesn't run. Download the artifact instead, unzip it into `web/e2e/` (paths inside match the repo), delete the marker file, review the PNG diffs and push.

The same regeneration is available by hand from the Actions tab (E2E → Run workflow → `update_snapshots`) once `e2e.yml` is on `main`; the marker file works on any PR branch, which is why it exists.

**Fixture baselines (the "Updating snapshots" marker, applied to the real-server screenshots).** The same marker file also regenerates the five real-server screenshots in `e2e/ui-checks/fixture-screens.fixture.test.ts`. On a same-repo PR with the marker, CI builds the fixture binary (about 10 minutes), runs `--project=fixture --update-snapshots`, and the same commit job adds those PNGs to the branch. Without the marker the fixture job is unchanged: nightly and manual only, and a skipped job passes `e2e-ok`. Never commit PNGs made on a laptop. The manual dispatch with `update_snapshots` does not regenerate them (it skips the fixture build); use the marker. On a marked PR the commit job needs the whole fixture suite to pass (`fixture-writes` and `fixture`): a failing spec in either stops the commit for all baselines, the core ones included, so read the `playwright-report-fixture` artifact first.

**A PR that changes a fixture screen on purpose regenerates its baseline.** A pull request compares only the mock baselines, so the nightly run is the first to see a fixture baseline go stale: it went red that way on 2026-12-07 (Search's toolbar and rows) and 2026-12-20 (the Settings navigation). If your change is meant to move what one of the five screens shows (Search for `lantern`, Discover, Alerts, a torrent's page, Settings > General), with the mock baselines or without, carry the marker so CI regenerates the fixture ones too, and check each new image against the change you meant before removing it. An image that differs in a way you didn't mean (rows or versions gone, a count changed) is a regression to fix, not a baseline: the marker regenerates from whatever the server shows. Without the marker, you can still compare before merge with a manual dispatch on your branch (`update_snapshots` off).

When a snapshot fails in CI, the failed part's `playwright-report-<n>` artifact (a pull request runs the suite as three jobs, `playwright (1 of 3)` and so on) holds the HTML report and the expected/actual/diff images (`test-results/`); an `*-actual.png` there can also be used as the new baseline.

Type-check the harness with `npm run e2e:typecheck` (`tsc -p e2e`, also run in CI).

## Keyboard-only flows

Name the file `*.keyboard.test.ts`; it runs in the `keyboard-only` project. Use the `kbd` fixture:

```ts
import { expect, test } from './support/test';

test('search → open → send', async ({ page, go, kbd }) => {
	await go('/search?q=ubuntu');
	await kbd.press('/'); // focus search
	await kbd.tabTo(page.getByRole('button', { name: 'Send' }));
	await kbd.press('Enter');
	// …
});
```

`page.mouse.*` throws, and a trusted pointer event (`pointerdown`, a `pointermove` that moved, or a click with `detail > 0`) is recorded; the fixture fails the test at teardown if any occurred. Do not call `locator.click()`, `hover()` or `fill()` in these tests: `click` and `hover` use the pointer; drive inputs with `kbd.press` / `page.keyboard.type`.

## Theme gate and reduced motion

`theme-gate.test.ts` loads with a stored dark theme while the OS asks for light and asserts that the root's `data-theme` and background are already the dark token at `DOMContentLoaded` and in the first animation frame (expected values come from `critical.css` / `static/themes.json`, not from the page). `reduced-motion.test.ts` asserts every duration token is 0 except `--duration-reduced-fade`.

## Size and Lighthouse

- Measure sizes with `npm run size:ci`, the build CI gates on. `npx size-limit` (and `npm run size`) refuse to run on a plain `npm run build`, whose chunk names and app id differ from it by a few bytes.
- `npm run size:ci` also fails if a brand raster (`/brand/**/*.{avif,webp,png}`, favicons excepted) is referenced from the first-load html, search JS or CSS (`.size-limit.mjs`).
- `npm run lhci` runs Lighthouse CI against `npm run preview` (build first): `lighthouserc.json` (mobile) then `lighthouserc.desktop.json`. It asserts LCP (mobile < 2.5 s, desktop < 1.0 s), TBT ≤ 100 ms (the lab proxy for INP < 100 ms), CLS ≤ 0.02 and total byte weight ≤ 100 KB. Reports are written to `.lighthouseci/` and uploaded as a CI artifact (no upload server). Locally set `CHROME_PATH=/opt/pw-browsers/chromium-1194/chrome-linux/chrome`.
