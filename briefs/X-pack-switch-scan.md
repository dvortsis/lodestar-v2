# X-pack-switch-scan: a pack switch-on puts its matches aside with a parallel scan
**Model:** Opus. **Branch:** `slice/X-pack-switch-scan`. **PR title:** `X-pack-switch-scan: <title>`.

## What
Part B2 of X-pack-switch-prompt, after B1 (#1564, the core gate).
- A pack switched on, or an override that makes a pack hold more, gets a background read-only scan of the stored torrents with the pack's prefilter.
- It uses min(4, cpus − 1) threads, at least 1, each on its own reader.
- It puts what may match aside (`LIST_PENDING`) for the writer's `judge_pending`.
- The prefilter is a superset of the pack's matches, so nothing the pack holds is missed.

## Spec
- `runner/standards.md`.
- The X-pack-switch-prompt brief and step-0 rulings (runner-state `briefs/X-pack-switch-prompt.md`), and the decisions of #1560 and #1564.
- The runner's 2026-12-18 ruling: a 5–13 min background scan at 50M is accepted.

## Owns
- `crates/pipeline/src/change_scan.rs` (new or as granted);
- the filter crate's prefilter helpers;
- `crates/pipeline/tests/**`, plus the writer wiring;
- `docs/decisions/*-X-pack-switch-scan.md`.
Step 0 confirms the owns:
- slot 4 (X-rejudge-parallel) owns `core_rejudge.rs` and `Writer::rejudge_core`;
- slot 1 (X-sig-change-aside) owns store `filter.rs` changes for signatures;
- slot 2 (X-notify-dispatch) owns a new store module.

## Step 0 (no code before the runner's ruling)
- The plan, and how the scan stays a superset (a property test over generated packs and names).
- How it shares readers and CPU with X-rejudge-parallel's pool. Reuse it if that fits.
- Measurements at 1M at 1, 2 and 4 threads.
- Owns and size. Split if over about 1,500 lines.

## Tests
- The superset property.
- Every match of a switched-on pack is put aside before the scan reports done.
- A second change mid-scan restarts it.
- A reader that fails.
- Shutdown and resume.
- No fixed sleeps.

## Process
`.claude/skills/steward/SKILL.md`. `ready-local` before the first push, then `ready <PR> <full sha>`.
