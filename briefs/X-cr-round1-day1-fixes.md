# X-cr-round1-day1-fixes: Round-1 tools keep the day's gluetun logs and bound the sample queue as designed

Runner brief, 2026-12-04T00:40Z. Opus, core (the round-1 harness decides a release gate). Report to the runner (session_01EYhgh4JX3AmHzKXPjYCoUg) by message.

- **Branch:** `slice/X-cr-round1-day1-fixes` from current main. **PR title:** `X-cr-round1-day1-fixes: Round-1 tools keep the day's gluetun logs and bound the sample queue as designed`.
- **Owns:** `infra/fleet/steps/vm/round1-coordinator.py` and its tests, `docs/soak/tools/linux/collect.py` and its tests, `docs/soak/tools/analyze_cr.py` only if it carries the same bound, `docs/metrics.md` (the `dht_sample_frontier` row only), `docs/soak/runsheets/host-round1-runsheet.md` (§6 step 10 and any line this changes), `docs/decisions/*-X-cr-round1-day1-fixes.md`, and this slice's own `runner/slices.yaml` entry and placement rule. Ask the runner before touching anything else.
- **Runs beside:** X-cr-round1-tunnel, which will later need the coordinator and the run sheet. Land quickly; it waits for you.

## What happened on round 1 day 1 (2026-12-01, lodestar-host)
1. **The gluetun logs were lost.** The watch shut the day down at 22:22:56Z and its `archive` saved each arm's redacted `gluetun.log`. Then, per run sheet §6 step 10, the after-leak tests ran (each `leak` recreates that arm's gluetun) and `archive` ran again. `save_gluetun_logs` re-read the logs from the new, empty containers for `[up_utc, shutdown_utc]` and overwrote the saved files: all three ended up 0 bytes. Every day would lose them this way.
2. **Arm B's collector stopped at 03:57:46Z with `three_consecutive_capacity_violations`**, which the coordinator lists in `PRODUCT_REASONS` (class 2). Its last four samples: `dht_sample_frontier` 19,942, then 20,004, 20,004 and 20,008. Every other bound was within limits (peer requests 80 of 80, outstanding under 1,024, cooling plus inflight about 104k of 200k, fetch lookups 80 of 256). The runner's reading: since #1112 (X-escalate-full-table), the gauge is `Sampler::frontier_len()` = frontier + held queue (`crates/dht/src/node/sampler.rs`, `MAX_FRONTIER` at line 31, `frontier_len` near line 910), each capped at 20,000, so with escalation on the gauge can reach 40,000 by design. `collect.py`'s bound (`dht_sample_frontier > 20000`) and `docs/metrics.md` ("at most 20,000") were never updated.

## The task
1. **Check the runner's reading of item 2 yourself first,** from the code, before building on it; this is the independent check the round's event classification needs. If you disagree, tell the runner before writing code.
2. **Logs:** once a day has a saved, non-empty log for an arm and `shutdown_utc` is set, `archive` keeps that log and its hash. Never overwrite it from a container created after the shutdown. A day whose log was never saved still reads it. Keep the "couldn't be read" note behaviour. Test with the existing stub `docker`: the after-leak order of §6 step 10 keeps the watch's logs.
3. **Bound:** the frontier bound follows the design: 2 × 20,000 when the arm's switch gauge shows the escalation switch on, 20,000 when off, and with no gauge the higher one (as `round1_bounds` already does for slots: an unknown switch never stops a run on a bound it may not have). Name the switch from the code. Update the `docs/metrics.md` row to say what the gauge counts and its two caps. Check `analyze_cr.py` for the same number.
4. **Decisions file** recording both, and what it means for day 1's B event (a stale harness bound, so the runner can diagnose it as not a product failure). Update the run sheet only where the behaviour changes.

## Rules
- Follow `.claude/skills/steward/SKILL.md`. Python tests for both tools must pass; run the repo's checks for anything you touch.
- No fixed sleeps in tests. No addresses, host names, keys or credentials in any file.
- **Finish:** a fresh independent reviewer, then message the runner `ready <PR> <full sha>`. The runner merges.
