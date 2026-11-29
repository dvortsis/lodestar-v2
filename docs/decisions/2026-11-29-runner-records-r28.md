# runner-records-r28 decisions (#1209)

This file records:
- the fix slices for M8-SEC-5's held findings (#1208);
- the runner's calls since r27.

The rulings are the runner's under §2.19 and §2.26. Flagged calls are listed for the owner, who can veto them (queue item 60). Held findings are named by id, severity and surface only (`docs/security/v1/README.md` §5).

## Plan changes
- **M8-SEC-5's ids are `S5-01` to `S5-31`.** README §4 numbers a finding within its surface. The runner's brief had named the S8 series, and the runner corrected it before the report merged.
- **Six new fix slices for M8-SEC-5's twelve held findings (all important).** Each owns its component, and the detail goes to its session by message only:
  - **X-sec-S5-11-12:** Windows host. The runner launches it first, in its slot 2.
  - **X-sec-S5-03-10:** key chain.
  - **X-sec-S5-02-04:** update.
  - **X-sec-S5-01:** update and API.
  - **X-sec-S5-05-07:** CI.
  - **X-sec-S5-08-09:** CI.
- **The order.** Four slices on `crates/lodestar/src/update/**` run one at a time:
  1. X-sec-S5-11-12;
  2. X-sec-S8-28 (blocking), which also waits for X-filter03-fix (#1204);
  3. X-sec-S5-03-10;
  4. X-sec-S5-02-04.

  None of them runs beside the other slices that own the update engine: X-update01-store01-fix, X-win-upd-first-rollback, X-sec-S8-33-38 and X-sec-S8-37.
- **X-sec-S5-01** follows X-filter03-fix in the API lane.
- **The two CI slices** follow X-sec-S8-42, because they share `.github/workflows/**`. They wait for the owner's answer to queue item 61, and never run beside the slices that share their owns. The notes in `runner/slices.yaml` name those slices.
- **R-v1-cut and G-v1-security** gain the six slices as dependencies.
- **New condition `owner-s5-settings` (queue item 61).** The runner gives the owner the items for M8-SEC-5's CI fixes directly. Nothing about them goes in the repository.
- **The 19 polish findings (S5-13 to S5-31)** go to the backlog (plan §4.4). The runner slices them later.

## Runner refinements since r27 (§2.19): flags for the owner
1. **The compose file keeps the web UI on the Docker host unless the user picks an address** (X-sec-S8-40, #1206). Unset, `LODESTAR_WEB_IP` defaults to `127.0.0.1`, so a home server sets its home-network address in a `.env` file. The native default and the image's bind are unchanged. This tightens a default; the user docs show how to open it to the home network.

## Still in the owner queue
- **Item 60:** the r27 flags and this file's flag.
- **Item 61:** the items above.
- **Items 48 to 58** are unchanged.
