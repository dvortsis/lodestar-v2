# runner-records-r32 decisions (#1259)

This file records the fix slices for M8-SEC-4's findings and for the findings of the 2026-11-13 full code review that are still open on `main`. It also records the lanes the Track Q filter queue now runs in. The rulings are the runner's under §2.19 and §2.26. Held findings are named by id, severity and surface only (`docs/security/v1/README.md` §5); their detail goes to each fix session by message.

## Why

- **The 1.0 cut waits on every blocking and important finding** (R-v1-cut's title, G-v1-security). The code review's findings were never all sliced, so the runner re-checked each one against `main` on 2026-12-04:
  - 101 were blocking or important and not already tracked by an id in `runner/slices.yaml`;
  - 9 were sliced and merged, and 12 were fixed by other work;
  - 78 still hold (3 blocking, 75 important, at the review's severity), and 2 couldn't be confirmed either way (FILTER-07 and TEST-06). FILTER-05 is now raised to blocking (below), so 4 are blocking.
- **M8-SEC-4 (#1258)** found 3 blocking and 15 important findings. One slice already fixes the three blocking ones (X-sec-S4-15-17-18).
- **FILTER-13 and FILTER-14 were already fixed** by #895. The runner records them done in runner-state, so the queue no longer waits on them.

## Plan changes

- **34 new slices**, all joining R-v1-cut. Every one but X-win-settings-bind-local also joins G-v1-security.
  - **Running or open, with no entry until now:** X-sec-S4-15-17-18 and X-sec-link-inputs (#1251).
  - **Track Q filter fixes (held):** X-filter05-fix (blocking), X-sec-S4-05-06-14, X-filter04-08-fix, X-sec-S4-lists-api, X-filter06-07-09-fix, X-sec-cr-filter-ui and X-sec-S4-07-10-12-13.
  - **Other held fixes, by area:** X-sec-cr-dht (with S4-09), X-sec-cr-wire, X-sec-cr-sources, X-sec-cr-api, X-sec-cr-cmp06, X-sec-cr-windows and X-sec-cr-release.
  - **Code-review fixes that aren't held:**
    - search: X-crfix-search02 (blocking), X-crfix-search-api (with WEBCORE-01, blocking) and X-crfix-search-index;
    - settings and logging: X-crfix-settings-logging (with LOGSET-01, blocking); LOGSET-03 rides with X-crfix-integrations;
    - by area: X-crfix-dht, X-crfix-store-import, X-crfix-enrich, X-crfix-sources, X-crfix-api-keys, X-crfix-api-insights, X-crfix-integrations, X-crfix-companions, X-crfix-update, X-crfix-platform, X-crfix-cluster03, X-crfix-web and X-crfix-ci-tests.
  - **X-win-settings-bind-local:** a small Windows settings fix the runner found.
- **Grouping:** one slice per area. Three that could pass ~3k lines (X-crfix-search-index, X-sec-S4-lists-api, X-sec-cr-wire) split at launch if their estimate is over it.
- **Shared files:** some slices that share files are chained by `deps`. The rest are kept apart by the launch rule (`runner/README.md` step 3): two slices whose owns overlap never run at once.
- **WIRE-01 rides with the held parser slice.** It isn't held itself, but it changes the same parsers.
- **Findings to confirm first:** FILTER-07 and TEST-06 couldn't be confirmed on `main`; INTEG-04 is latent and WEBCORE-04 was rated likely by its reviewer (both counted in the 78). Each fix session confirms its own in step 0 and drops it if it no longer holds.
- **The notifications and digest gap** (INTEG-01, APIFEAT-03, APIFEAT-04 and LOGSET-03; `docs/build-plan.md` §0.2 says it needs a decision on what Settings says until delivery is built): X-crfix-integrations, which now carries LOGSET-03 too, brings both scopes in step 0: building delivery, or Settings saying plainly that nothing is sent yet. The runner rules on it there; X-crfix-api-insights waits for that slice, and records the ruling in that slice's decisions file.
- **Known-finding hand-offs:** the security reviews still open (M8-SEC-1, -2, -3, -7, -8) take the findings in their areas as known, and don't report them again.

## Track Q lanes (runner's call)

- **The filter queue no longer runs as one line.** It now runs as three lanes, and one slice from each lane can run at the same time. The runner narrows each slice's owns by message at launch, so slices in different lanes never share a file.
  - **F1, the filter and classify crates:** X-sec-S4-15-17-18 → X-filter05-fix → X-apifeat01-fix → X-filter12-fix (now with S4-16) → X-sec-S4-05-06-14 → X-filter04-08-fix.
  - **F2, the api, sources and lodestar crates:** X-sec-S4-lists-api (after X-sec-S4-15-17-18, which shares crates) → X-filter06-07-09-fix; X-sec-cr-filter-ui follows X-apifeat01-fix.
  - **F3, the store, pipeline and search crates:** X-filter02-fix (blocking) → X-sec-S4-07-10-12-13, with X-filter03-leftovers as before.
- **Why:** the filter queue is the longest chain before the cut. Before this change it ran one slice at a time even where two fixes touch different crates.
- **X-filter02-fix's dependency on X-filter12-fix is removed:** its place at the end of the queue was provisional, and it's blocking.
- **X-apifeat01-fix now follows X-filter05-fix:** both are blocking and in lane F1, and FILTER-05 is the smaller fix.
- **APIFEAT-01's fix choice is unchanged:** the runner decided it under §2.69 (2026-11-13). The fix session gets it by message.
- **X-win-service-smoke now also waits on X-crfix-update.** This keeps r30's rule that the service smoke test runs on the update engine as 1.0 ships it.
