# runner-records-r33 decisions

The runner's records for its 2026-12-04T06:03Z plan and throughput review: updated estimates on the dashboard, and two small slices it found. The rulings are the runner's under §2.19 and §2.26; no owner decision, gate or owner-set number changes.

## Estimates
- The dashboard's Estimates entry now reads as of 2026-12-04T06:03Z, from runner-state `tools/estimate.py` over the last 14 days (19 slices, median 4.4 h from launch to merge, six build slots).
- The crawler at 100 a minute (the v0.6 gate): likely 2026-12-10. The 1.0 cut: likely 2026-12-10, or 2026-12-11 if slices run slow. 1.0 ready to tag: likely 2026-12-13.
- All three moved by four days since the 2026-11-29 figures. Round 1 on the owner's box hasn't run yet, and the crawler chain still sets the tag date.

## New slices
- **X-filter-budget-undecided (Opus, core).** The §20.8 filter budget gate failed "undecided" on `main` twice since 2026-11-29, on the same kind of case each time: one case whose passes spread 19-24% in all three attempts. A spread that steady is the case's own, not the host's, so the gate's re-measure can't settle it. The slice makes that case's measurement stable. The budget, its cases and its statistic are the owner's and stay as they are.
- **X-e2e-baselines-guard (Sonnet, helper).** The job that commits regenerated e2e baselines checks the e2e and fixture results but not the change-detection result, which `e2e-ok` already requires. The slice adds that check. It's defence in depth: today a failed change detection already skips the jobs whose outputs the condition reads.

Neither joins R-v1-cut; both are CI hygiene the runner launches when a slot fits.
