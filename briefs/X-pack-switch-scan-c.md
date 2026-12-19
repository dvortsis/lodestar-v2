# X-pack-switch-scan-c: the library scan a pack switch-on runs, part 2
**Model:** Opus. **Branch:** `slice/X-pack-switch-scan-c` from the latest `main`. **PR title:** `X-pack-switch-scan-c: <title>`.

## What
Part 2 of X-pack-switch-scan-b. Part 1 (#1569) recorded which pack changes make the packs hold more and keeps the scan state (`crates/store/src/pack_scan.rs`). This part runs the scan and stops a strengthen-only change from putting the full core re-judge due.
- `crates/pipeline/src/change_scan.rs` (new): the read-only scan over the stored torrents, run on X-rejudge-parallel's reader pool (#1568). It uses the pack prefilter and puts what may match aside (`LIST_PENDING`) for the writer's `judge_pending`.
- One heavy-job permit: the scan and the core re-judge never run their pools at once, and the core re-judge has priority. The pool's `Setup::yield_hook` is the place: take the permit before a claim, release it after the chunk is judged, hold none inside a read group, keep the 25 ms read-transaction rule. If permits can be withheld past the pool's `LOST` (30 s), raise `Setup::lost`.
- Writer wiring. The rule-set load takes `LISTS_EPOCH_KEY`.
- A strengthen-only change stops putting the full re-judge due. If a scan stops failing, it falls back to `core_due_from_start`.

## Spec
- `runner/standards.md`.
- The briefs `X-pack-switch-prompt.md`, `X-pack-switch-scan.md` and `X-pack-switch-scan-b.md` (its conditions 1–5 carry over).
- The decisions of #1564, #1566, #1568 and #1569.

## Conditions from #1569's reviews
The runner sends them by message at launch. Each is handled in this PR and named in its decisions file.

## Owns
- `crates/pipeline/src/change_scan.rs` (new);
- the permit lines in `crates/pipeline/src/core_rejudge.rs` and `crates/pipeline/src/core_rejudge/parallel.rs`;
- the scan's wiring in `crates/pipeline/src/writer.rs`;
- `crates/store/src/pack_scan.rs`, plus the store and API lines part 1 touched for a strengthen-only change;
- `crates/pipeline/tests/**`;
- `docs/decisions/*-X-pack-switch-scan-c.md`.
- `crates/store/src/unverified.rs`, `crates/cluster/**` and `crates/pipeline/src/coordinator.rs` belong to other slots: don't edit them.

## Step 0 (no code before the runner's ruling)
- The plan: the permit, the seed rule, the restart rule for a second change mid-scan, progress and resume, the fallback, and how the put-aside interacts with B1's core gate.
- Size. Split if over about 1,500 lines.

## Tests
- Every match of a switched-on pack is put aside before the scan reports done (against the exact check).
- A second change mid-scan restarts it.
- A reader that fails.
- Shutdown and resume.
- The core re-judge takes priority for the permit.
- A failing scan falls back to the full re-judge.
- No fixed sleeps.

## Process
`.claude/skills/steward/SKILL.md`. `ready-local` before the first push, then `ready <PR> <full sha>`.
