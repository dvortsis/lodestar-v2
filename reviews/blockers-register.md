# Blocker register

Kept by the runner under `reviews/blockers.md`. Public: held security detail is named by id,
severity and surface only. Status is one of new, fixing, known, parked or fixed. Times are UTC.

| id | key | found | class | impact | root cause | fix and route | status |
|---|---|---|---|---|---|---|---|
| B-1 | ci:operator-tripwire/pull_request_target:startup_failure | 2026-12-04T01:0xZ | external (GitHub policy) | The tripwire's PR leg hasn't run since 12-04; every PR shows a failed run | Since 2026-12-02, GitHub blocks `pull_request_target` in public repos unless an Actions event policy allows it | Owner: allow the trigger for this one workflow file (owner_queue). Stopgap: the hourly sweep leg still runs; truth.py expects this failure. Comes off when a PR's run starts (X-guard-startup) | known |
| B-2 | ci:unsafe-policy-guard/pull_request_target:startup_failure | 2026-12-04T01:0xZ | external (GitHub policy) | Main's copy of the unsafe-code check hasn't run on PRs since 12-04 | As B-1 | Owner: as B-1, for this file. Stopgap: every heartbeat runs main's check over main (ok at a5d73ef0, 2026-12-05T19:2xZ); each PR's own CI copy still runs. Comes off with B-1 | known |
| B-3 | flake:CI | 2026-12-05T20:0xZ | test or flake | Two CI re-runs on 12-05 before 07:00Z, both green on the second attempt | Checked in the first attempts' logs: index::population_tests::passes_stop_after_a_removal_while_updates_go_on (search, queued purges not awaited) and replay::a_replay_twice_counts_once (pipeline spool test, lease not awaited) | Fixed by X-flake-purge-queued (#1305, merged 08:01Z) and X-flake-spool-replay (#1306, merged 08:37Z); no re-run since. A new re-run reopens it | fixed |
| B-4 | pr:1231:stale | 2026-12-05T20:0xZ | process | None today: X-fixture-hidden-note's PR has been idle since 11-30 | Left from the Duet period; the runner was told to leave it alone | Parked until the runner takes it into a slot or lists it for closing | parked |
| B-5 | plan:X-sec-S5-05-07 | 2026-12-05T19:1xZ | plan | The rank-7 ready slice can't launch | The held detail for S5-05..07 (M8-SEC-5 report) isn't in the runner's held files | Runner: recover the detail from the M8-SEC-5 record or re-derive it with a held re-read of the CI and release surfaces, then launch | new |
