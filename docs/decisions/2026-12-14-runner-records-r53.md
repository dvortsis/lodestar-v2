# Runner records r53 decisions

The runner's calls since r52, flagged to the owner under `docs/owner-decisions.md` §2.19. None reverses or loosens an owner decision, weakens a security decision or changes an owner-set number. Size limits follow §2.26.

## The runner session builds again (owner, §2.110)
- **Recorded as `docs/owner-decisions.md` §2.110,** with a marker on §2.106. The owner told the runner session on 2026-12-13 to continue as the orchestrator with up to four slots. Slots 5 and 6 stay paused.

## Slices added to `runner/slices.yaml`
- **The held fixes sliced from M8-SEC-1, M8-SEC-2, M8-SEC-3 and the code review since r52,** merged or running. Each is named by id, severity and surface only, with component-level `owns` (`docs/security/v1/README.md` §5).
- **Queued:** X-sec-S3-06 (S3-06, S3-07 and S3-21), after X-sec-S1-25; X-sec-S3-20, after X-sec-S3-06; X-sec-S3-02 (S3-02, S3-09 and S3-10) and X-sec-S3-03.
- **Follow-ups:** X-sec-S2-11-tests, X-sim-recalibrate, X-crfix-sources-b, X-dht-worker-control-teeth, X-wk-gate-harness-dedupe, X-nofile-raise and X-prepush-quiet.
- **`runner/dashboard.yaml`** places them all under the code-review fixes.

## The security release and the 1.0 gate
- **R-sec-cut** waits on the blocking fixes sliced since r52 as well, following its entry's rule that a blocking held fix sliced later joins it: X-sec-S1-26-29, X-sec-S1-21-30, X-sec-S1-31-33, X-sec-S1-24, X-sec-S2-01-10, X-sec-S2-02-06, X-sec-S2-03-09 and X-sec-S3-06. X-sec-PIPE-01 joins it too, with X-pipe01-fix, the earlier PIPE-01 fix that it completes.
- **G-v1-security** lists every fix slice added here.
- **R-v1-cut** waits on the same fix slices.
- **S3-02, S3-03 and S3-20 (important) each get a fix slice** (X-sec-S3-02, X-sec-S3-03, X-sec-S3-20), and the held polish findings S3-09 and S3-10 ride with S3-02, so the release meets §2.98's "no open held findings". None needs an owner answer.

## Held findings
- **A polish finding that points at a held finding is held with it** (runner). `docs/security/v1/README.md` §5 says so. Held polish findings are listed with the held ones in M8-SEC-3's report.
- **The held fixes' own decisions files record the runner's step-0 calls** that a user could notice, as §2.19 refinements. They are flagged to the owner here:
  - `2026-12-13-X-sec-S1-24.md`, `2026-12-13-X-sec-S1-26-29.md`, `2026-12-14-X-sec-S1-21-30.md` and `2026-12-14-X-sec-S1-31-33.md` (surface 1);
  - `2026-12-13-X-sec-S2-01-10.md`, `2026-12-14-X-sec-S2-02-06.md`, `2026-12-14-X-sec-S2-03-09.md`, `2026-12-14-X-sec-S2-04-05.md`, `2026-12-14-X-sec-S2-07-08-20.md` and `2026-12-14-X-sec-S2-11.md` (surface 2);
  - `2026-12-14-X-sec-S3-04.md`, `2026-12-14-X-sec-S3-05.md` and `2026-12-14-X-sec-S3-19.md` (surface 3);
  - `2026-12-14-X-sec-PIPE-01.md` and `2026-12-14-X-sources-bind-held.md`.

## Other calls flagged to the owner
- **X-crfix-sources (#1469, #1472):** a start-up jitter on a restart's first poll; seen items expire; new source health fields and UI text; the saved config shown in the form, with secrets left out and unknown keys kept; the `setup` and `not_a_feed` codes. Size limits (§2.26): SourcesScreen 35.9 kB, the Sources dialogs 43.18 kB.
- **X-sim-recalibrate (#1464):** the runner accepted five calibration levers beyond its go, recorded in its decisions file.
- **WK-G (#1449):** a 95 % parity threshold and a 60 MiB worker RSS allowance, recorded in its decisions file.
- **The Duet builder's handback (#1437, #1442, #1443):** a 256 MiB free-space margin and at most three old snapshots before a migration; small size raises for search (§2.26); the Help term reorder dropped to stay inside the Help budget.

## Corrections
- **`2026-12-14-M8-SEC-3.md`** said its polish line twice; the repeat is gone.
- **`2026-11-29-X-vpn-bind-win.md`** gains a pointer to `2026-12-12-X-vpn-weak-host-check.md`, which corrects it on Windows' weak-host send and forwarding.
