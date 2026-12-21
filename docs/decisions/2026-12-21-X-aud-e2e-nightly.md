# X-aud-e2e-nightly decisions

Audit finding F-004 (runner records r50): the nightly real-backend Playwright run (`e2e.yml` on its schedule) failed 6 of its last 20 nights. This slice read every red scheduled E2E run on `main` from 2026-11-20 to 2026-12-20 (8 of 30) from its job logs, grouped the failures by cause, and fixed the one cause still open. Architecture §17 (the UI gates); `web/e2e/README.md`.

## The red nights, by cause
| Nights (UTC) | Job | What failed | Cause | Status |
|---|---|---|---|---|
| 2026-11-29 | all-themes (pseudo-locale step) | `pseudo-locale, phone › insights`: "english a: Nyaa", "english td: Nyaa" | The check read the page before its late levels loaded (below) | **Fixed here** |
| 2026-11-30, 12-01, 12-03, 12-04 | fixture | the search, discover and torrent baselines; on 12-01 also `search-facets` and `search-keyboard` | A server-side regression on `main`: the fixture server showed different results on Search, Discover and a torrent's page. Product code, not the tests; recorded in b57658bcd3 | Fixed on `main` before the 2026-12-05 night; no test change |
| 2026-12-07 | fixture | the search baseline (2,424 pixels) | #1350 and #1356 changed Search's toolbar and rows; their PRs compare only the mock baselines | Baseline regenerated (`2026-12-07-runner-main-nightly.md`) |
| 2026-12-14 | fixture-writes | `settings-form` Undo and `filters-flows` floor rule: page never rendered | `settings-form` left its browser contexts open, past the server's 32 connections per address | Fixed by abec44c01d |
| 2026-12-20 | fixture | the settings baseline | #1590 changed the Settings navigation; same gap as 2026-12-07 | Fixed by #1609 |

Green since: 2026-12-15 to 2026-12-19 (5 nights) apart from 2026-12-20, which #1609 fixed.

## The pseudo-locale check reads the settled page
- **Why it failed one night in twenty.** Insights loads its lower levels (Movement, Funnel, Segments, Serve) through `Lazy.svelte`: when near the viewport, or when the browser is idle (at most 2 s). The check read the page as soon as `main` held pseudo text, so whether Segments was there was a race it usually lost. On 2026-11-29 Segments arrived first, and the check flagged the by-source rows.
- **It now waits for the settled page** with the shared `settle()` (`e2e/support/settle.ts`, already used by the smoke and all-themes specs): the route's own `ready` condition, then no `aria-busy` region and no skeleton left, each with a 10 s deadline. Not the route's heading, which the pseudo build writes in pseudo text. Every late level is now checked every night, not one night in twenty.
- **A source's name is the server's data, not hard-coded English.** The by-source rows show each source by the name its plugin reports (`sourceLabel`, X-insights-source-names); the mock sends "Nyaa". The spec lets through a text that is exactly one of the names the Insights route's own mock sends (`overviewFixture().segments.by_source`, the DHT left out because the app names it "DHT" from its catalogue), on that route only. It's in the spec, not in `scripts/pseudo-locale.mjs`'s `ALLOWED` list, because it's derived from the route's mock and `scripts/` is outside this slice; the `inLegal` exception (the server's own legal text) is the precedent.

## Fixture baselines and pull requests
- **Three of the five causes are one gap:** a pull request that changes a fixture screen (2026-12-07, 2026-12-20) or what the fixture server returns for one (2026-11-30 to 12-04) compares only the mock baselines, so the fixture baselines go stale on `main` and only the next night shows it.
- **`web/e2e/README.md` now says so** where it describes the fixture baselines: such a PR carries the marker so CI regenerates them, and the runner checks the new images against the intended change.
- **Not changed here:** running the fixture screens on pull requests. That's a new pull-request job (a release build of about 10 minutes on each push that changes a web input) and a change to what `e2e-ok` requires, so it's the runner's call; it's in the PR description as a question.

## Not product bugs
None open. The 2026-11-30 to 12-04 regression was a product change, already fixed on `main` by the time this slice ran.
