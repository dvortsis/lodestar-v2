# Runner records r57 decisions

This PR records round 1's end (`docs/owner-decisions.md` §2.112) and the runner's decisions on the owner-queue items the owner handed over (§2.113). It also lists the runner's calls since r56, which are flagged to the owner under §2.19.

## Round 1 ends at its verdict (§2.112)
- **The result:** `not_judged` (host steal) on every counting day, and `pending_retry` for the selection. Round 1 picked no candidate.
- **The latency finding becomes X-latency-searchable.** G-v1-crawler now depends on it, since the RC re-measure is judged at the same 600 s p95.
- **CR-COMB waits on the runner's next plan record.** It turns on the round-1 qualified candidate's switches by default, and round 1 qualified none. That record sets the defaults the release candidate is measured with, and how G-v1-crawler reaches them. It also lowers the VM's CPU steal first (§2.112).
- **Owner-queue item 63 (round 1's run-sheet steps) closes.**
- **A new run-sheet rule, §7:** steps 1 to 3 run for every day, a replaced or invalid one too, because `manifest` refuses a day without them. Round 1's §8 hit this twice.
- **Two non-blocking notes from #1488's review stay as they are**, because round 1 is over and the tool's hash is in its record:
  - a type check on the event's arm;
  - a comment naming "latest after-test only".

## The owner-queue items the owner handed over (§2.113)
- **65:** X-systemd-netlink adds AF_NETLINK to the unit's `RestrictAddressFamilies`, and nothing else. R-v1-cut depends on it.
- **3:** X-nightly-off-v1. 1.0 offers Stable and Beta only. An install already set to Nightly moves to Beta with a notice. R-v1-cut depends on it.
- **5 and 37:** closed.
  - 5: the Backups share change isn't needed.
  - 37: debrid cache status stays out until after 1.0.
- **26:** X-coldstart-walk takes the walk-through's place as a gate input. G-v1-design depends on it.
- **47 and 52:** rewritten in the queue, so each lists only the owner's own steps.
- **52, the benchmark machine:** `docs/operations/bench-runner.md` recommends "a virtual machine on a host you don't otherwise use". The runner chose a dedicated VM on the Unraid box instead (§2.19 flag).
  - The safeguards are the doc's own: the VM can reach the internet only, enforced on the Unraid side; each job runs in a container that's deleted afterwards; and no credential is kept on the VM.
  - It's never lodestar-host, and never runs during a crawler run.
  - The Root session proposes the VM and its network rules, and the runner checks them before anything is made.

## Calls since r56 (§2.19 flags)
- **X-sec-S7-15b (#1487):** the size budget for Wizard steps (loaded on demand) went from 60.91 KB to 60.97 KB, under §2.26.
- **#1489 and #1490's decisions files:** each heading gains its PR number, as `docs/decisions/README.md` asks.

## New slices
- **X-sources-confirm-polish-b:** merged as #1490.
- **X-search-key-view:** a follow-up from #1485's review.
- **X-systemd-netlink**, **X-nightly-off-v1**, **X-latency-searchable** and **X-coldstart-walk**, as above.
