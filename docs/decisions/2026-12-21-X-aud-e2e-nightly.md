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

Green 2026-12-15 to 2026-12-19 (5 nights); red 2026-12-20, fixed by #1609.

## The pseudo-locale check reads the settled page
- **Why it failed one night in twenty.** Insights loads its lower levels (Movement, Funnel, Segments, Serve) through `Lazy.svelte`: when near the viewport, or when the browser is idle (at most 2 s). The check read the page as soon as `main` held pseudo text, so whether Segments was there was a race it usually lost. On 2026-11-29 Segments arrived first, and the check flagged the by-source rows.
- **It now waits for the settled page** with the shared `settle()` (`e2e/support/settle.ts`, already used by the smoke and all-themes specs): the route's own `ready` condition, then no `aria-busy` region and no skeleton left, each with a 10 s deadline. Not the route's heading, which the pseudo build writes in pseudo text. Every late level is now checked every night, not one night in twenty.
- **A source's name is the server's data, not hard-coded English.** The by-source panel shows each source by the name its plugin reports (`sourceLabel`, X-insights-source-names); the mock sends "Nyaa". The spec lets through a text node inside `insights-by-source-panel` that is exactly one of the names the Insights mock sends for its sources (`overviewFixture().segments.by_source`, without the DHT, which the app names "DHT" itself). Not an attribute, and not the same word anywhere else on the page. It's in the spec, not in `scripts/pseudo-locale.mjs`'s `ALLOWED` list, because it's derived from the route's mock and `scripts/` is outside this slice; the `inLegal` exception (the server's own legal text) is the precedent.

## Fixture baselines and pull requests
- **Three of the five causes reached `main` the same way:** a pull request changed a fixture screen on purpose (2026-12-07, 2026-12-20) or changed what the fixture server returns for one (2026-11-30 to 12-04, a regression), and a pull request compares only the mock baselines, so only the next night showed it.
- **`web/e2e/README.md` now says so** where it describes the fixture baselines: a PR that changes one of the five screens on purpose carries the marker so CI regenerates them, and its author checks each new image against the change they meant. An image that differs in a way nobody meant is a regression, not a baseline: the marker regenerates from whatever the server shows (b57658bcd3 had to put three such images back).
- **Not changed here:** running the fixture screens on pull requests, which would catch all three before merge. That's a new pull-request job (a release build of about 10 minutes on each push that changes an input) and a change to what `e2e-ok` requires, so it's the runner's call; it's in the PR description as a question.

## Not product bugs
None open. The 2026-11-30 to 12-04 regression was a product change, already fixed on `main` by the time this slice ran.
