# Runner records r61 decisions

Covers #1505, #1506, #1507, #1508 and #1509, and the owner's decisions about testerbox, the dedicated testing machine (`docs/owner-decisions.md` §2.116 to §2.119).

## Owner decisions recorded
- **§2.116:** the import pilots run on testerbox. That changes §2.52 for imports only. The decision was relayed through testerbox's session, and the runner acted on it as a relayed decision that touches no security or content-safety rule and no owner-set number.
- **§2.117:** testerbox is also the 10M benchmark runner. The machine holds a Remote Control login and the owner's import data, against `docs/operations/bench-runner.md` safeguard (a). That's a security trade-off, so the runner acted only once the owner confirmed it in the runner session.
- **§2.118:** testerbox sits on the ISP's router, apart from the home network. That meets the guide's step 1, point 2.
- **§2.119:** option B, a stored fine-grained key and a root loop that registers one ephemeral runner at a time. It takes the place of typing a registration token for each runner (§2.113, §2.114).
- **The guide's steps 3 and 4 are done** (2026-12-16). The runner checked through the rulesets API that "release branches" is active (creation, update, deletion and force pushes) and that `runner-guard` is required in "Protect main". The fork approval setting can't be read from here; it's taken from the owner's report, relayed by testerbox.
- **The owner deleted `slice/M8-SEC-6`,** as r59 asked; the runner checked that it's gone.

## Slices
- **X-sec-S6-17 (#1505):** S6-17 and S6-24 (important); surface: the companion manager (M8-SEC-6). Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). Its calls are in `docs/decisions/2026-12-15-X-sec-S6-17.md`.
- **X-sec-S6-16 (#1507):** S6-16 (important); surface: the companion manager, its API and the Companions screen (M8-SEC-6). Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). Its calls are in `docs/decisions/2026-12-16-X-sec-S6-16.md`.
- **X-sec-S6-15 (#1506):** S6-15 (important); surface: worker mode (M8-SEC-6). Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). X-sec-S1-25's session confirmed no overlap with its grant.
- **X-sec-S6-18:** S6-18 (important); surface: the companion manager (M8-SEC-6). Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). Launched in slot 3; its grants are below and in its `owns`.
- **X-cr-latency-regimes:** launched in slot 4.
- **G-import-1M (#1508, the run sheet; #1509, the results): passes** (runner's verdict, build-plan §0.6).
  - **Speed:** 2,785/s end to end, against 2,000/s (write 5,410/s, drain 5,735/s).
  - **Size:** 895.7 B per torrent all in, against about 2.3 KB. 85.1 % of these rows carry Bitmagnet's `no_info`, so the figure isn't general (`docs/decisions/2026-12-16-G-import-1M-r2.md`).
  - **Removal by job:** exact at store level. The `hash:` sample's 46 of 50 is the harness: the Adult default hides rows from a `hash:` search. The runner accepted that diagnosis. G-import-10M confirms it with `not_shown_before`.
  - **The other figures:** search p95 25 ms at 4 clients, cold start 0.95 s, restore to searchable 173 s. They're under the line at 1M on SATA; the targets are for 10M.
  - **R1, the restore before it:** input B, the PostgreSQL 16 data directory, restored with `bitmagnet_check` passing: 12,403,806 torrents, UTF8.
  - **Watch items for G-import-10M:**
    - memory: a peak of 888 MB under load and 620 MB idle, against the 1 GB line;
    - input #2: `lodestar import inspect` couldn't read it as the unprivileged pilot user (`source_unavailable`). The 10M run sheet decides how it's read.
- **`ext:bench-runner` holds.** Bench 10M, smoke only, dispatched on main at 2a82e38f, ran on testerbox's ephemeral runner from 2026-12-16T04:53:59Z to 05:03:42Z and passed: build 4 min 35 s, smoke 4 min 30 s. The job's peak memory was 4,035 MiB, page cache included, and a fresh runner registered 1 s after it ended.

## Runner rulings for the pilots on testerbox
- **Lodestar never runs as root on testerbox.** It parses the owner's real data, which is untrusted input, and the machine holds a root-only key (§2.119).
  - Every `lodestar` command runs as an unprivileged system user through `setpriv`, inside the driver's own network and mount namespaces.
  - A failed preflight check is a stop. No permission is loosened to get past one.
  - The detail is in `docs/decisions/2026-12-16-G-import-1M.md`.
- **The bench loop pauses for the whole pilot,** with a timer that resumes it if the pilot's session can't.
- **8 h for the whole run,** enforced, against the brief's 12 h default.
- **The relevance check isn't re-run on the owner's data:** the synthetic fixture doesn't depend on it.

## §2.19 flags (refinements of owner decisions; the runner flags them to the owner)
- **#1505:** `<data>/companions` and `<data>/companions/<id>` must not be links. Either one is refused with `config_path_link`.
- **#1505:** every process a companion starts ends when the companion stops or is removed. A process left running on its own ends at the next sweep. If that can't be confirmed, the start reports `stop_incomplete` and waits.
- **#1507:** with a sandbox level of `none`, an install needs an explicit acknowledgement: a checkbox in the screen and the wizard, `accept_unsandboxed` in the API, `--accept-unsandboxed` in the CLI. Without it, the answer is `409 unsandboxed_unconfirmed`.
- **#1508:** the pilot's preflight checks file by file that the pilot user can open nothing under the bench key's folder, rather than that it can't list the folder. The key is a file, and the names aren't secret.

## §2.26 calls (performance and UX; the runner's)
- **#1507's four size limits,** each the `npm run size:ci` measurement plus 0.25 kB, for the install's sandbox notice in en and zh:
  - Settings companions parts (on demand): 31.75 → 33.23 KB, measured 32.98 kB;
  - Settings CompanionsScreen (first view): 33.6 → 34.22 KB, measured 33.97 kB;
  - Wizard steps (on demand): 60.97 → 62.24 KB, measured 61.99 kB;
  - Sources companion chip and setup (on demand): 29.25 → 31.18 KB, measured 30.93 kB.
- **A SATA SSD is accepted as testerbox's bench disk.** It's a measuring condition; the §3 budgets stay as set.
  - The owner said, relayed, that SATA is what the machine has.
  - Every report from testerbox names its disk.
  - A pass on SATA counts, since a figure that passes there passes on NVMe too.
  - A fail on a row bound by disk speed (import write rate, index build, cold-cache search) comes to the runner as "fail on SATA", and the runner decides it before it counts against a gate. A fail on a row bound by CPU or memory counts as it stands.
  - Testerbox's results are kept as a series of their own, never mixed with figures from other machines.
  - `docs/operations/bench-runner.md` offers a SATA SSD with that note.

## Grants recorded
- **#1505 (X-sec-S6-17):**
  - `crates/lodestar/src/update/supervisor.rs`;
  - `crates/lodestar/src/settings/golden/logs_catalog.txt` (re-blessed);
  - `web/src/lib/features/settings/logging/event-names/companions.ts` and its `messages/en.json` and `zh.json`.
- **#1507 (X-sec-S6-16):**
  - `crates/lodestar/src/companions.rs`, `crates/lodestar/src/companion_wiring_guided_tests.rs`;
  - `crates/lodestar/src/cli/companion.rs` with its clap arguments, and `cli/mod.rs` (a parse test);
  - `web/src/lib/features/wizard/companion/**` and the wizard's `messages/en.json` and `zh.json`;
  - `web/src/lib/features/settings/companions/**`;
  - `web/.size-limit.mjs` (the four entries above);
  - `web/e2e/companions.routes.test.ts` and `web/e2e/ui-checks/focus-return.keyboard.test.ts` (a mock field).
- **#1506 (X-sec-S6-15):** `crates/pipeline/src/worker.rs` (`WorkerLeases::retoken` and its test).
- **X-sec-S6-18:**
  - `crates/lodestar/src/companion_wiring.rs` and `crates/lodestar/src/companions.rs`, with their tests;
  - `crates/api/src/**` and `crates/api/tests/**`;
  - `web/src/lib/api/openapi.json` and `schema.d.ts` (regenerated);
  - `web/src/lib/features/wizard/companion/**`, `web/src/lib/features/settings/companions/**` and `web/src/lib/features/companions/**`;
  - `web/.size-limit.mjs` (measured raises only), and the e2e mocks;
  - one dev-dependency line in `crates/lodestar/Cargo.toml`.
- **`runner/slices.yaml`:** X-sec-S6-16's and X-sec-S6-18's `owns` list their grants. X-sec-S6-16 was launched with `web/src/lib/features/settings/companions/**`, which its entry missed.

## Plan and dashboard
- **build-plan §0:** the import pilots run on testerbox, so they leave the Unraid box's calendar. "A choice worth making" is answered.
- **`runner/dashboard.yaml`:**
  - `bench-runner` is met;
  - `import-host` names testerbox;
  - the G-import gate's measure carries the 1M result;
  - owner queue item 52 becomes the key's rotation;
  - item 71 keeps only `unsafe-policy-guard`.

## Follow-up candidates (not sliced yet)
- **A CI line for the pilot's own tests:** `ci.yml` runs `docs/operations/imports/pilots/smoke/`'s tests and not `pilots/1m`'s. `ci.yml` is reviewed under the bench guide's step 3, so it wasn't granted to the gate slice. A later CI slice adds it.
- **The smoke generator and search checks:** the default packs hide about a third of its synthetic names (36,997 of 90,000). A search check that reuses it samples only rows that search shows, as #1509's harness does.
- **From #1505:**
  - a smoke check with a real companion (FlareSolverr) under the global sweep;
  - an attention reason of its own for `stop_incomplete` (P4);
  - exact-input regression tests for S6-17 and S6-24, held until the release.
- **From #1507:**
  - a check at start that the host's sandbox level matches what the install acknowledged;
  - the user guide's companions chapter (`docs/user/08-add-companions.md`): the Sandbox row, the warning, the checkbox and `--accept-unsandboxed`.
- **From #1506:** its exact-input regression test goes in the disclosure slice after the release.

## Notes
- **How the runner reaches testerbox's session:** through runner-state `inbox/testerbox.md`, watched as the test VM's inbox is (owner, 2026-12-16T03:03Z, in the runner session). The runner posts each run there as an entry naming its run sheet.
- **The scheduled Release on main at 6d65005c failed** in the Windows MSI job's Smoke step (install, run, uninstall), with every build step before it green. That's B-22's step. No log was reachable. A second smoke failure there goes to B-22's fix slice.
