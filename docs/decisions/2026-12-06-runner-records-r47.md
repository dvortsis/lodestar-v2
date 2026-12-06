# Runner records r47 (#1346)

The build runner's records for 2026-12-06, after r46 (#1342). The calls below are the runner's under `docs/owner-decisions.md` §2.19 and §2.26. The ones listed under "Flags for the owner" go to the owner when this PR merges. No owner decision changes.

## Blocker reviews (2026-12-06T09:33Z and 15:33Z, and between)
The runner's blocker register gained B-13 to B-22:
- **B-13 and B-21 (process):** public text said more about held findings than id, severity and surface: a register row, wording in merged slice work, and a held slice's first commit, pushed before its hygiene review because the stop hook asks a session to push unpushed work.
  - Fixed forward on the register; the held slices were rebuilt as one neutral commit each on fresh branches; the old branches go to the owner by message.
  - The rule now lives in `runner/standards.md` §5 item 9 and the steward skill's §1 item 7 (below).
- **B-14 and B-15 (main CI):** a filter proptest and the `tpdb` fuzz harness failed on main's push run. Fixed by X-flake-normalize-tpdb (#1352), test-only.
- **B-16 (E2E):** the /welcome no-layout-shift check failed on a PR with no web changes. X-flake-welcome-cls (#1355) found the cause: the wizard's step list reflowed when the font swapped in. The Network step's own shift, which predates #1355, went to X-welcome-network-step. B-16 stays watched for a clean week of E2E.
- **B-17 (main Release):** the image build's parallel amd64 and arm64 stages raced on the shared cargo cache mounts. Fixed by X-docker-cache-lock (#1353); main's next Release publish was green.
- **B-18 and B-19:** five of six slots run, by choice, while the account's seven-day usage limit is near; X-filter12-fix's long run was expected.
- **B-20 (E2E on PRs):** red runs on three branches had three causes, two of them already fixed. A recurrence gets its own slice.
- **B-22 (main Release, Windows smoke):** the smoke's check after Repair read the ACL of SQLite's `-shm` file just as it vanished, and the file was back when the skip re-checked it. It's the third time since 2026-12-04, since Repair can start the service and SQLite keeps creating and removing its side files during the walk.
  - **Fix (this PR):** `packaging/windows/smoke.ps1` stops the service, with a bounded wait, before the walk. The script already starts it again after the check.
  - The smoke runs only in `release.yml`. This PR's own Release run passed it, but one green run can't show an intermittent race is gone, so B-22 stays watched over main's next Release runs.

## New slices
- **X-flake-normalize-tpdb** (core, Opus; B-14 and B-15): merged #1352. Granted the `long_words_read_in_parts` proptest in `crates/filter/src/normalize.rs`.
- **X-docker-cache-lock** (helper, Sonnet; B-17): merged #1353.
- **X-flake-welcome-cls** (web, Opus; B-16): merged #1355. Granted one comment line in `web/src/lib/theme/tokens.css`.
- **X-win-smoke-paths** (helper; from the runner's review of #1351): merged #1358. The Windows service smoke also runs when `crates/lodestar/Cargo.toml` changes.
- **X-welcome-network-step** (web, Opus; B-16): the setup wizard's Network step keeps Back and Continue still whatever the network check answers. Running; a non-reachable answer moved Continue by 136–168 px.
- **X-filter12-fix-c** (core, Opus): follow-ups from X-filter12-fix-b's review (important, child-safety core; detail held). The runner gives the session the detail by message. It joins R-v1-cut's and G-v1-security's deps.
- **X-logscrub-cut** (core, Opus): a LOGSCRUB follow-up (important, log redaction; detail held), after X-logscrub-anchored. The runner gives the session the detail by message. It joins R-v1-cut's and G-v1-security's deps.

## Step-0 rulings and grants
- **X-filter12-fix:** part 1 (#1345) moves CORE_VERSION 5 → 6, so stored torrents are judged again; part 2 (X-filter12-fix-b) moves it 6 → 7. A release user jumps 5 → 7 once.
- **X-crfix-platform (#1349):** grants for the stop deadline in `crates/pipeline/src/lib.rs` (`Pipeline::stop_within`), the bind split in `address.rs` (listen, then arm; the deadline counts from arm), the stop lines in `docs/user/04` and `Start Lodestar.cmd`, and the `stop_saves.rs` test.
- **X-dra-search-toolbar (#1350):**
  - DR-a-05 option (a): the count says "searchable in all", with an accessible description of what isn't counted.
  - DR-a-08: a runner refinement of the review's suggestion. At 360 px and below (`width < 23rem`), More sits on the count line, and View is a native select.
  - DR-a-09: in browse, the strip and its Clear all show only when there is a chip or `hidden`. Granted `query/Live.svelte`.
- **X-dra-results-rows (#1356):** DR-a-19 takes both of the review's options (the panel ends at the drawer's edge, and the overlay starts below the toolbar). DR-a-10: actions leave the flow on a fine pointer in the ≤480 px container tier. DR-a-11: no new strings. Granted `DetailHostBody.svelte`, `detail/host.css` and the adaptive e2e cases.
- **X-win-upd-manual-rollback-2 (#1354):** granted `crates/store/src/open.rs` (one new function, `open_immutable`, for display-only reads, with a test) and one doc line in `update/mod.rs`.
- **X-flake-welcome-cls (#1355):** the Latin font preload in `app.html` was dropped after review. It bought about 0.00014 CLS, and its one run came with two unexplained E2E failures.

## Size raises (§2.26)
The first view is unchanged in each case.
- **#1350 (X-dra-search-toolbar):** the lazy Results toolbar 5,808 B (+148 B), and the on-demand index-state banners 4,427 → 4,637 B (+210 B). The fix round wrote out the full screen-reader sentence. Both are over the +32 B grant, and accepted.
- **#1356 (X-dra-results-rows):** Search results (lazy) 45,126 → 45,221 B (+95 B), Detail drawer 28,328 → 28,476 B (+148 B), Alert route 35,844 → 35,912 B (+68 B). Discover grows within its limit.

## Fixed forward in this PR
- `docs/decisions/2026-12-06-X-dra-results-rows.md`: the heading's PR number, and the size baselines as main measured them.
- `web/src/lib/features/search/results/row.css`: a comment on the actions' end padding (12 px less the ring inset).
- `docs/decisions/2026-12-06-X-docker-cache-lock.md`: `locked` could add up to about 11.5 min, less in practice, since both compiles share the runner's CPUs. It now cites §2.89 for the hours with no CPU load tests, and architecture §11. CI run ids removed.
- `docs/decisions/2026-12-06-X-win-service-smoke.md`: CI run and job ids removed.
- `docs/ui-glossary.md` `searchable`: the banner example now reads "…2,208 searchable in all", as #1350 left for this PR.
- `runner/slices.yaml` X-flake-welcome-cls: the owns and grants as #1355 merged them.

## Building pauses (the owner, 2026-12-06)
- The owner decided at about 17:10Z that the slices in flight finish and merge, then the build sessions pause to save usage for testing. No new slice starts: X-logscrub-cut was stopped before its step 0.
- The runner keeps answering round 1, merges the in-flight PRs after review, and turns off its 6-hourly throughput and blocker reviews meanwhile. The dashboard's "now" notes say so.

## Process
- **Held work** (B-13 and B-21): public text names a held finding by id, severity and surface only, and that includes every commit subject and body, which a merge commit carries onto `main`. A held branch's first push waits for the runner's hygiene review, whatever the stop hook asks (`runner/standards.md` §5 item 9; steward skill §1 item 7).

## Candidates for later (no slice yet)
- **X-dra-overlay-strip** (from #1356's review): at 1024 px with the drawer open, hovered row actions cover the title strip and the index banner wraps tall. The 640–1023 px narrow overlay still covers the toolbar's end.
- **X-index-gap-count** (from #1350): the server counts the documents that aren't searchable in all, so the banner can show the exact gap.
- **X-svc-stop-during-start** (from #1349's review, pre-existing): a service Stop that arrives while the services are starting drops the start mid-way.
- Short stop still waits for the steps before the pipeline (a reordering, from #1349).
- A deadline on uploads while the store can't be written (from #1340): today the upload request waits.
- Refusing a manual rollback away from a version the signed manifest marks as a security release (from #1354's `/security-review`).

## Flags for the owner (§2.19)
- **X-crfix-platform (#1349):**
  - The updater's 2 s wait stays in the short stop.
  - If writing the arm record panics, the record isn't stored.
  - The console worker stops gracefully on close, log-off and shutdown.
- **X-win-upd-manual-rollback-2 (#1354):**
  - `lodestar rollback --update` works on Windows (an administrator prompt and a confirmation).
  - A rollback request older than 1 h is refused.
  - History records a manual rollback as rolled back (manual).
  - The lost-torrents count leaves out unserved torrents.
  - Accepted residual: the service account can ask for the one-step manual Roll back. The helper still decides from SYSTEM's staging folder.
  - With no snapshot, the manual rollback has no time bound.
  - The version rolled back from stays skipped until a newer release.
  - The scrub runs after the stop and before the hash, the order S8-28 set, not the brief's.
- **X-win-smoke-paths (#1358):** the ci.yml comment says every run leaves the service installed. That's fine on GitHub-hosted runners, where each job gets a fresh VM.
- **From open slices, flagged when they merge:**
  - X-sec-S4-09-b (#1361, merged) and X-sec-S5-08-09: one refinement each (detail held until disclosure).
