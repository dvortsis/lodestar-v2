# runner-records-r43 decisions

The runner's records from the slices that landed or reached step 0 between r42 and the 2026-12-05T18:03Z review. The calls below are the runner's under `docs/owner-decisions.md` §2.19 and §2.26 and are flagged to the owner (the dashboard's "Runner calls flagged to you (2026-12-05, records r43)" note). No owner decision or owner-set number changes.

## New slices

- **X-logscrub-fix-6** (LOGSCRUB-09, important, log redaction; detail held). It is a new finding from X-logscrub-fix-5's reviews and gates the 1.0 cut and G-v1-security, as fix-5 does. It runs one at a time with X-sec-S7-06, which shares `crates/log` and follows it.
- **X-notify-dispatch** (1.0 fill work): notification delivery, from X-crfix-integrations' step 0. It covers:
  - the dispatcher and a de-duplication table;
  - §18.7's private-source mapping;
  - delivery records;
  - update and health sources;
  - HMAC-SHA256 webhook signing.
- **X-send-files** (fill work): send selected files to a download client. It takes X-crfix-integrations' INTEG-03 part, which that slice defers.
- **X-guard-startup**: since 2026-12-04, every `pull_request_target` run of `unsafe-policy-guard` and `operator-tripwire` ends in `startup_failure`, so neither leaves a check run. The tripwire's scheduled runs pass, and neither file changed. The runner can't see the cause and has asked the owner for the run's error text (owner queue item 64). The slice launches once the cause is known, and then re-runs main's unsafe-code check over the pull requests merged since 2026-12-04. The runner's merge check now lists workflow runs that fail to start for a pull request's head.
- **X-insights-1m-perf**: a 1M-row bench run (from #1319) misses its budgets on main for the Insights all-time and 30-day stages, the all-time overview, and a 32-word Did you mean. It isn't a CI gate yet. Step 0 measures on main first.
- **X-win-upd-post-install-notice**: the Updates screen says when an update went ahead without a way back. Today that case shows only as Event Log event 901 (from the review of #1295). It runs after X-win-auto-install.
- **D-vpn-guide-followups**: a glossary link from chapter 8 and an appendix A question for the VPN page (from the review of #1322).
- **X-workers-enable-wording** and **X-worker-systemd-unit**, both from WK-19's step 0 (see below).

## Changed slices

- **X-sec-S7-05** also fixes S7-13 and S7-14 (important, companions), which came from the review of #1320. Its title names all three. The detail is held (`docs/security/v1/README.md` §5).
- **WK-19's chapter is `docs/user/09-add-workers.md`,** following the guide's numbering. It also gets its lines in the index, README, revisions, glossary and appendix A, and workers tests in the docs screenshot spec.
- **Owns recorded as granted at step 0 or during review:**
  - X-sec-S7-01-04 (#1320): the Settings and API web files, and `sources-plugins` with its tests;
  - X-docker-build-date (#1318): one line in `system/info.rs`;
  - X-win-upd-first-rollback (#1295): the update `check` and `msi` modules, the updates DTO and web screen, and its guide pages.
- **X-filter-budget-flood-commit is closed with no PR.** Its step 0 measured only 2 to 3 % won back, below the 5 % floor. The runner reads the 51.4 and 50.9 µs results as noise on the reference runner. The budget and the gate are unchanged. If the case goes red again, the next step is a design slice for a cheaper prefilter key.

## Flags for the owner (§2.19, §2.26)

- **The search tokenizer changes version, 1 to 2** (X-crfix-search-index-b). After that update, Lodestar rebuilds its search index once in the background:
  - about 1.5 h at 10M torrents;
  - about 18 GB of free disk while it runs.
    The old index serves searches and follows new torrents until the new one is ready. The release notes will say so.
- **The FlareSolverr that Lodestar generates** (the compose and Unraid profiles) sets `LOG_LEVEL=warning` (X-sec-S7-05).
- **Notification channels show "(not active yet)"** with an honest summary of what each would send, until X-notify-dispatch lands (X-crfix-integrations).
- **Windows `settings get` versus the service** (X-win-settings-bind-local, #1316): with `LODESTAR_DATA_DIR` naming the service's folder, `settings get` reports 127.0.0.1:8090 while the service listens on 0.0.0.0:8090. This deliberately matches a hand-run `serve`.
- **APIFEAT-01** (blocking, rules): the runner chose between the two held options, under the owner's delegation (§2.69). X-apifeat01-fix builds it; the detail is held.
- **Turning workers on** (WK-19): the guide documents setting `enabled = true` under `[cluster]` in `config.toml`, which is what the shipped Workers screen says.
  - The API's `workers_off` message, the Unraid template and the compose file name an "Allow workers" switch that the UI doesn't have. X-workers-enable-wording makes them agree with the screen.
  - `packaging/systemd` has no unit for a worker; X-worker-systemd-unit adds one.

## Process

- **Round 1's day-1 repeat steps went out late.** After the owner's answers of 2026-12-04 (§2.103), the runner owed the next run-sheet steps and posted them only on 2026-12-05T18:14Z.
  - Round 1 resumes with a repeat of day 1 inside its first attempt, on the same image and declaration. That uses 1 of the round's 2 repeats (CR-SPEC-R1 §5 and §8).
  - The estimates moved a day later because of it.
- **A slice session's ready message went unread.** It reached the runner on a channel it doesn't read, so #1295 waited about 4 h after it was ready. The runner now also checks each open slice PR's head and its session's events at every review.
