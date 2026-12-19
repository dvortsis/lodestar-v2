# X-pack-switch-scan-b: the library scan a pack switch-on runs
**Model:** Opus. **Branch:** `slice/X-pack-switch-scan-b`. **PR title:** `X-pack-switch-scan-b: <title>`.

## What
Part B2b of X-pack-switch-prompt. It follows B2a (#1566, the pack prefilter) and B1 (#1564, the core gate).
- A pack switched on, or an override that makes a pack hold more, gets a background read-only scan of the stored torrents.
- The scan runs the pack prefilter (`crates/filter/src/packs/prefilter.rs`) and puts what may match aside (`LIST_PENDING`) for the writer's `judge_pending`.
- It adopts X-rejudge-parallel's reader pool (`crates/pipeline/src/core_rejudge/parallel.rs`, slot 4) once that merges. It adds one heavy-job permit, so the scan and the core re-judge never run their pools at once, and the core re-judge has priority.

## Spec
- `runner/standards.md`.
- The briefs `X-pack-switch-prompt.md` and `X-pack-switch-scan.md`, and the decisions of #1560, #1564 and #1566.
- The runner's 2026-12-18 ruling: a 5–13 min background scan at 50M is accepted.

## Conditions from B2a and its review
1. **Prefilter inputs:** the scan passes the gate the same `(name, files)` the engine classifies, with padding honoured by `hold_sig::layout(piece_len, flags)`. The other-readings input is the same `Other` the judgment uses. Change `Prefilter::new` to take `&Other` and call `is_some()` inside. Document on `new` that `may_match` is sound only against a judgment whose `Facts.class` is today's classification of the same name and files.
2. **Pin the rules' versions:** add each rule's current manifest version to `every_rule_has_a_gate_decision`'s table, asserted against `Manifest::builtin()`. Also `assert_eq!(lodestar_classify::CLASSIFY_VERSION, <today's>, "re-check the prefilter's classifier conditions")`. Add a deterministic boundary test for the duplicated tiny-video constant.
3. **Prefilter nits:**
   - `text()` short-circuits when other readings are met, instead of computing eagerly.
   - `the_generator_reaches_every_rule` uses a fixed 1,500 cases.
   - The generator adds:
     - lists over `MATCH_FILES`;
     - an ASCII-incompatible legacy encoding;
     - the missing dangerous extensions (cmd, vbs, hta, ps1, jar, jse, vbe, wsf, htm) and document/image double extensions.
4. **SP-3/SP-4 (runner ruling, 2026-12-19):**
   - These two read only what the writer counts at commit. Switching the Spam pack on applies them to torrents as they next pass the writer, not to the stored library.
   - Record this in the decisions file. The switch prompt's text must not claim those two rules re-check the stored library.
5. **Selectivity:** FK-1 and UC-3 pass most media torrents, so switching on Fakes or unauthorised-copy is close to a full scan. State the cost in the decisions file.

## Owns
- `crates/pipeline/src/change_scan.rs` (new);
- `crates/filter/src/packs/prefilter.rs` and its tests;
- `crates/pipeline/tests/**`;
- `docs/decisions/*-X-pack-switch-scan-b.md`.
- **After X-rejudge-parallel merges, the runner grants:**
  - the permit lines in `crates/pipeline/src/core_rejudge.rs` and `crates/pipeline/src/core_rejudge/parallel.rs`;
  - the scan's wiring in `crates/pipeline/src/writer.rs`.

  Until then, don't edit those files. Build the scan against a small trait you own, and wire it once the pool lands.

## Step 0 (no code before the runner's ruling)
- The plan: the scan's restart rule for a second change mid-scan, its progress record, resume after restart, and how its put-aside interacts with B1's core gate and the core re-judge.
- The permit: who takes it, priority, and what the scan does while the re-judge holds it.
- Size. Split if over about 1,500 lines.

## Tests
- Every match of a switched-on pack is put aside before the scan reports done (against the exact check).
- A second change mid-scan restarts it.
- A reader that fails.
- Shutdown and resume.
- The permit: the core re-judge takes priority.
- No fixed sleeps.

## Process
`.claude/skills/steward/SKILL.md`. `ready-local` before the first push, then `ready <PR> <full sha>`.
