# X-sec-S2-11: held fix for S2-11

Runner brief, 2026-12-14. Opus, core. Fresh Opus review plus /security-review.

- **Who decided:** the runner, building again on the owner's word (2026-12-13, "Continue as the orchestrator with up to 4 slots"). M8-SEC-2 (#1448) held this finding. It gates G-v1-security for 1.0.
- **Slice:** the runner adds its `runner/slices.yaml` entry in a records PR. Don't add or edit one.
- **Branch:** `slice/X-sec-S2-11` from current `main`.
- **PR title (exact):** `X-sec-S2-11: Track Q: S2-11 fix`
- **Owns (component level):** `crates/filter/**`, `docs/decisions/*-X-sec-S2-11.md`. No other filter slice runs beside you.
- **Child-safety core:** the filter engine holds the child-safety core. Any change must be stricter-only for the core: never fewer core matches on any input.

## The finding
- S2-11, important. Surface: the filter engine (M8-SEC-2).
- **Its detail comes from the runner by private message only.** Never put it in a file, commit message, PR body, review reply or comment. Public text names it by id, severity and surface only.

## Do
1. **Step 0:** read the detail the runner sends. Check the finding against current main: say whether it still holds, with the code path, and give your plan and test list. Message the runner and wait for `go`.
2. **Fix** with the smallest change that closes the finding. Fixes may only tighten behaviour; don't loosen anything. A new limit or default that a user would notice is a §2.19 flag: name it at step 0.
3. **Tests:**
   - the finding gets a test that fails with the fix removed and passes with it;
   - name the tests neutrally (no mechanism in names or messages);
   - no fixed sleeps; any waits use deadlines of at least 10 s.
4. **Checks:** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and the affected crates' tests. Run the filter fuzz targets for a few minutes each.
5. **Decisions file:** `docs/decisions/2026-12-1x-X-sec-S2-11.md` (the date you open the PR), by id, severity and surface only.

## Rules
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`. The runner merges.
- Every push to this branch waits for the runner's hygiene check. Message the runner before each push.
- One PR, under 1,500 changed lines; tell the runner at step 0 if it won't fit.
