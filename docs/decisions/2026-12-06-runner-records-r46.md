# Runner records r46 (#1342)

The build runner's records for 2026-12-06, after r45 (#1335). The calls below are the runner's under `docs/owner-decisions.md` §2.19 and §2.26, and the one listed under "Flags for the owner" goes to the owner when its PR merges. No owner decision changes.

## The blocker review (2026-12-06T03:33Z)
The runner's blocker review registered five new entries, B-8 to B-12, in its blocker register:
- **B-8:** the log scrubber's rule-by-rule design. Each review of it found new spellings of the same held family.
- **B-9:** the boot shell's layout-shift (CLS) margin is thin. Main measures en 0.00093 against the 0.001 limit.
- **B-10:** Lighthouse's total-byte-weight budget has about 21 B of room on main.
- **B-11:** slices edit files outside their owns.
- **B-12:** main's push runs queue behind each other at dozens of merges a day.

## New slices
- **X-shell-pill-width** (B-9; helper, Sonnet; Track U fill work, not in R-v1-cut's deps): the top bar's status pill keeps its width while the shell boots.
  - A min-width reserves the stand-in pill's width. Measured CLS: en 0.000135, zh 0. Open PR #1341.
  - After X-dra-status-pill. Granted: `web/src/lib/theme/tokens.css` (one `--pill-w` token) and `docs/design-tokens.md` §7 (one row).
- **X-first-view-headroom** (B-10; helper, Sonnet; Track U fill work): Search's first view gets byte headroom back.
  - The goal is at least 1,024 B of room, with no gate lowered and no budget raised.
  - It adds a size entry for the Toaster chunk, which no entry measures today.
  - After X-shell-pill-width. The runner grants the first-view files at step 0.
- **X-ci-main-concurrency** (B-12; helper, Sonnet; fill work): a newer push to main cancels the heavy jobs of a superseded main run.
  - Every post-merge drift check still runs on each merge: status-connector, size and the slices/dashboard check.
  - Never beside X-guard-startup.
- **X-filter-exception-inert-ui** (helper, Sonnet; fill work): the filter exceptions screen shows an exception that no longer applies. X-filter12-fix adds a field to the exceptions list saying an exception never applies; this slice shows it. Owns refined at step 0.
- **X-logscrub-anchored** (B-8; core, Opus): LOGSCRUB-09 follow-up (important, log redaction; detail held).
  - A new strict level anchored on the credential's name, merged with `only_more` as each level is, and measured on the benign set first.
  - The runner gives the session the follow-up list by message. After X-sec-S7-06, and one at a time with any slice that shares `crates/log`.
  - It joins R-v1-cut's and G-v1-security's deps next to X-logscrub-fix-6.
- **X-filter16-fix** (core, Opus): FILTER-16 (important, child-safety core; detail held), found during X-filter12-fix's step 0.
  - It includes a store migration, which takes the next free number. The runner gives the session the detail by message.
  - After X-filter12-fix-b. It joins R-v1-cut's and G-v1-security's deps.

## Folds
- **X-glossary-drift** also brings the user guide's "saved search" wording in line with Create alert, now that X-alert-noun (#1336) has changed the app. It gains X-alert-noun as a dependency.
- **X-ci-main-concurrency** owns `web.yml` as well as `ci.yml`, since both run on every push to main.

## Step-0 rulings (2026-12-06)
- **X-filter12-fix is split in two PRs.** It keeps its id and title; this PR fixes S4-16, and its owns narrow to the filter crate, the classify payload and its tests, the filters API and its tests, and the API schema. **X-filter12-fix-b** (core, Opus) takes FILTER-12 as part 2:
  - after X-filter12-fix and X-crfix-enrich;
  - the runner gives the session the detail by message and grants the exact files;
  - it joins R-v1-cut's and G-v1-security's deps next to X-filter12-fix;
  - `/security-review` and a fresh second read.
- **X-crfix-enrich-b and X-filter12-fix-b share pipeline call sites.** They may run side by side only on those call-site lines; whichever merges second resolves.
- **X-sec-S7-06:** brief 2026-12-06, after X-logscrub-fix-6 (#1332), which joins its deps.
  - Granted: `.github/scripts/log_lint.py`, `.github/scripts/test_log_lint.py` and one test line in `crates/lodestar/src/windows/logfile.rs`.
  - The file log drops a line's text past 16 KiB, as the ring and the stream already do.
  - X-logscrub-anchored follows it.

## Review rulings
- **#1337 (X-dra-status-pill):** the pill reads "Crawler status" / "爬虫状态…" instead of "Status" / "状态". The words DR-a-04 proposed fail the CLS guard (0.0013 measured).
- **#1336 (X-alert-noun):**
  - Search results (lazy): 45,000 → 45,127 B (+127 B). That's over the 45 kB per-view figure; the bar loads only with `create-alert`.
  - Alert route → 35,844 B; Compare route → 22,967 B.
  - A new entry, "Create alert from Search (on demand)", at 30.1 KB.
  - "Alert dialogs (on demand)" tightened from 27 to 22 KB.
  - The help_ch_alerts_1 and search_home_saved wording is accepted.

## Size raises (§2.26)
- **CSS:** 19,820 → 19,824 B measured (+4 B), for the stand-in pill's reserved width (X-shell-pill-width, #1341, open; B-9). Granted. X-first-view-headroom wins the bytes back.

## Process
- **Edits outside a slice's owns** (B-11). The usual cause is a formatter run over a whole folder.
  - The steward skill's self-review gains a step before `ready`: run `git diff --stat origin/main...HEAD`, check every file against the slice's owns and the runner's grants, and restore anything else.
  - `runner/README.md` step 4: the runner runs its owns check, every changed file against the slice's owns and its recorded grants, before review and again before merge.

## Polish for later (from #1339; no slice yet)
- The global stream cap of 64 counts streams, not sockets.
- The web's "Too few searches" wording for an empty p95.
- The bench mirror of metrics 8 and 9.

## Flags for the owner (§2.19)
- **From open slices, flagged when they merge:**
  - X-crfix-enrich-b (#1340): while the store can't be written, ingest and fetching pause instead of dropping batches.
