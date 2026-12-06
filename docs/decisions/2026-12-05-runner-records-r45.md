# Runner records r45 (#1335)

The build runner's records for 2026-12-05, after r44 (#1328). The calls below are the runner's under `docs/owner-decisions.md` §2.19 and §2.26, and the ones listed under "Flags for the owner" go to the owner, who can veto them (the dashboard's "Runner calls flagged to you (2026-12-05, records r45)" note). No owner decision changes.

## New slices: the M8-DR-a fixes
- **Source:** M8-DR-a (#1330, `docs/review/v1/early/findings.md`) found 3 blocking, 4 important and 14 polish findings. The runner grouped them into slices by screen and owned files, then adjusted the grouping: **X-dra-blockers** replaces its X-dra-swarm-table and X-dra-logs-narrow, so DR-a-01 and DR-a-03 (both blocking) go in one PR (#1334, open).
- **Which ones gate the cut:** a slice that fixes a blocking or important finding joins R-v1-cut's deps. M8-DR lists no fix slices, and G-v1-design waits on R-v1-cut, so the design gate waits on them too.
  - **X-dra-blockers:** DR-a-01 and DR-a-03 (blocking): the detail swarm table and Logs at 320 px.
  - **X-dra-search-toolbar:** DR-a-02 (blocking), DR-a-05 (important), DR-a-08 and DR-a-09 (polish). DR-a-05 includes a small check of what the 7 unexplained results are; no API change. After X-alert-noun, which owns the search strings.
  - **X-dra-status-pill:** DR-a-04 and DR-a-06 (important). The first-load budget of W9 and S-search-1 has about 0.8 KB left, so the lazy load stays and the pill gets a neutral placeholder only.
  - **X-dra-results-rows:** DR-a-19 (important), DR-a-10 and DR-a-11 (polish). After X-alert-noun; never beside X-dra-search-toolbar, because `IndexState.svelte` is under `search/results/`. At step 0 it may take the drawer host, `features/detail/DetailHost.svelte` and `host.css`.
- **Track U fill work (polish only, not in R-v1-cut's deps):**
  - **X-dra-detail-compare:** DR-a-13, DR-a-14 and DR-a-15. It owns `features/detail/**` except `swarm/`, and except the drawer host (`DetailHost.svelte`, `host.css`) if X-dra-results-rows takes it. It runs after X-dra-blockers, which shares `features/detail`.
  - **X-dra-discover-tabs:** DR-a-17.
  - **X-dra-updates-wording:** DR-a-20, with the settings About screen (owns refined at step 0). After X-win-auto-install: it edits the `settings/updates` messages, and hiding Pause when automatic installs are off depends on Windows auto-install.
  - **X-dra-companions-nav:** DR-a-22, in the settings navigation (owns refined at step 0).
  - **X-dra-search-home:** DR-a-12, after X-alert-noun.
- **Folded into open slices** (notes only):
  - DR-a-18 (the alert detail header at 320 px) into X-alert-noun;
  - DR-a-21 (the Rule packs step's closing paragraph) into X-first-run;
  - DR-a-23 (dense control height for text links and small buttons; a consistency note, not a WCAG failure) into X-ctl-geometry.
- **Kind, model and placement:** all nine are helper slices on Sonnet, each with its own decisions file in owns. One `X-dra-*` placement rule puts them beside M8-DR-a.

## Other slice changes
- **X-crfix-enrich is split in two PRs** (step 0). It keeps SRC-01 and SRC-03 and its owns, retitled as part 1. **X-crfix-enrich-b** (core, Opus) takes PIPE-03 as part 2:
  - a failed store write keeps the judged batch and retries with back-off, with the fence re-checked on every try;
  - it owns `crates/pipeline/src/**` and `crates/pipeline/tests/**`, and never runs beside X-store02-pipe02-fix;
  - it joins R-v1-cut's and G-v1-security's deps next to X-crfix-enrich.
- **X-notify-dispatch** also takes the digest's scheduler and sending (APIFEAT-04; see X-crfix-api-insights below):
  - the due time;
  - a catch-up of the latest missed period, once;
  - once per period across restarts, using this slice's de-duplication table.

  The digest labels come off with it. Its owns gain `crates/api/src/digest.rs` and `crates/lodestar/src/settings/insights.rs`.
- **X-win-install-at-window** (core, Opus, new): Install at the next window, the follow-up named at X-win-auto-install's step 0. `InstallWhen::Window` stays `not_built_yet` until it lands. It's 1.0 fill work, not in R-v1-cut's deps, placed next to X-win-auto-install.

## Step-0 rulings (2026-12-05)
- **X-win-auto-install:**
  - an MSI with no way back is never installed unattended, security fixes included, because every update is rolled back automatically on failure (`docs/owner-decisions.md` §2.13);
  - the updater helper refuses an unattended request with no way back, and a request without the new field counts as not unattended;
  - Install at the next window is a follow-up (X-win-install-at-window);
  - granted: `update/policy.rs` (`Reason::Platform`) and two notice lines in the `settings/updates` messages.
- **X-crfix-api-insights:**
  - APIFEAT-04, option B: the digest's scheduler and sending move to X-notify-dispatch. This slice fixes APIFEAT-03 and APIFEAT-06 and records the move;
  - APIFEAT-06: at the per-session cap (still 4), a session's oldest event stream is replaced instead of the newest being refused. This refines the caps entry in `docs/architecture.md` §16, which stays as written until that PR records it. The global cap still answers 429.
- **X-crfix-enrich:** split in two PRs (above).
- **X-alert-noun:** the "set up notifications" link ships hidden behind one flag until X-notify-dispatch lands.

## Size raises (§2.26)
Granted today:
- **Compare route:** 22.92 → 22.96 KB (X-crfix-integrations, measured 22,959 B).
- **Settings connection messages:** 4.3 → 4.51 KB (X-crfix-integrations).
- **Notifications first view:** 46.24 → 46.51 KB (X-crfix-integrations).
- **Insights first view:** 46.03 → 46.24 KB (X-crfix-integrations).
- **Detail sections (on demand):** → 51,137 B (X-dra-blockers, measured 51,105 B + 32 B). Granted; that PR is still open.

## Process
- **Claims are checked against the code** (blocker register entry B-7, "review:claims-unchecked"). The steward skill's self-review now checks every claim in the PR description and decisions file before the PR is called ready:
  - a named test exists, runs in CI and fails without its change, cited by test or file:line;
  - an "equivalent to" or "same as before" claim has a test or oracle that covers the cases;
  - numbers (sizes, timings) are copied from the measurement, not computed.

  `runner/standards.md` §5 gains the reviewer's side: a claim without evidence is a finding, and a review finding is reproduced on `main` before it's called pre-existing. The steward skill also says to write the branch out in full when pushing (`git push -u origin slice/<id>`), never a bare `git push`.
- **The owner cuts `release/v1.0`.** Since #1333 the merge-guard hook refuses release-line pushes from every session. R-v1-cut's notes and `docs/build-plan.md` §0.2 say so.
- **Estimates as of 2026-12-06T00:03Z** (the runner's throughput review): the dashboard's Estimates note and the round-1 roadmap step carry the new dates; the release cut is a day later when slow, and all three dates follow round 1's start.

## Flags for the owner (§2.19)
- **From #1325 (X-crfix-search-index-b, merged):**
  - the tokenizer version bump starts a one-off background rebuild of the search index: about 18 GB of free disk at 10 M torrents, and about 1.5 h;
  - the rebuild walks the index in place instead of blue/green;
  - the walk can run up to about 8× slower while ingest is busy.
- **From #1333 (X-sec-S5-05-07, merged):**
  - the published image is a cold rebuild of the smoke-tested commit (the publish timeout goes from 60 to 90 min);
  - tag releases wait for the owner's approval at publish;
  - packaging PRs start release caches cold;
  - cutting a release line (`release/vX.Y[.Z]`) is owner-only, so the owner cuts `release/v1.0`; sessions write branch names out in full when pushing.
- **From open slices, flagged when they merge:**
  - X-win-auto-install: no unattended install without a way back;
  - X-crfix-api-insights: the per-session event stream cap replaces the oldest stream.
