# X-sec-S2-11: held fix for S2-11

Runner brief, 2026-12-13. Opus, core. Fresh Opus review plus /security-review.

- **Who decided:** the runner, building again on the owner's word (2026-12-13, "Continue as the orchestrator with up to 4 slots"). M8-SEC-2 (the API, search and the web UI; #1448) held these findings. The blocking ones gate G-v1-security for 1.0.
- **Slice:** the runner adds its `runner/slices.yaml` entry in a records PR. Don't add or edit one.
- **Branch:** `slice/X-sec-S2-11` from current `main`.
- **PR title (exact):** `X-sec-S2-11: Track Q: S2-11 fix`
- **Owns (component level):** `crates/filter/**`, `docs/decisions/*-X-sec-S2-11.md`. The runner narrows these by message at launch if another slice is running beside you.
- **Order:** after X-sec-S2-01-10 merges. Child-safety core: changes may only make the filter stricter, and it gets an unanchored second read before merge. Don't run beside X-sec-S1-25.

## The findings
- S2-11 important. Surface: the filter engine (M8-SEC-4's surface) (M8-SEC-2).
- **Their detail comes from the runner by private message only.** Never put it in a file, commit message, PR body, review reply or comment. Public text names them by id, severity and surface only.

## Do
1. **Step 0:** read the detail the runner sends. Check each finding against current main. For each finding, say whether it still holds, with the code path, and give your plan and test list. Message the runner and wait for `go`.
2. **Fix** with the smallest change that closes each finding. Fixes may only tighten behaviour; don't loosen anything. A new limit or default that a user would notice is a §2.19 flag: name it at step 0.
3. **Tests:**
   - each finding gets a test that fails on main and passes with the fix;
   - name the tests neutrally (no mechanism in names or messages);
   - no fixed sleeps; any waits use deadlines of at least 10 s.
4. **Checks:** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and the affected crates' tests. Run the fuzz targets for the code you touch for a few minutes each. If the API changes, regenerate `openapi.json` and `schema.d.ts` and run the web checks.
5. **Decisions file:** `docs/decisions/2026-12-1x-X-sec-S2-11.md` (the date you open the PR), by id, severity and surface only.

## Rules
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`. The runner merges.
- Every push to this branch waits for the runner's hygiene check. Message the runner before each push.
- One PR, under 1,500 changed lines; tell the runner at step 0 if it won't fit.
