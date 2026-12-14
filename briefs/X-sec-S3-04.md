# X-sec-S3-04: held fix for S3-04

Runner brief, 2026-12-14. Opus, core. Fresh Opus review plus /security-review.

- **Who decided:** the runner, building again on the owner's word (2026-12-13, "Continue as the orchestrator with up to 4 slots"). M8-SEC-3 (sources, feeds, importers, plugin egress, credentials, consent) held this finding. It gates R-v1-cut.
- **Slice:** the runner adds its `runner/slices.yaml` entry in a records PR. Don't add or edit one.
- **Branch:** `slice/X-sec-S3-04` from current `main`.
- **PR title (exact):** `X-sec-S3-04: Track Q: S3-04 fix`
- **Owns (component level):** `crates/integrations/**`, `docs/decisions/*-X-sec-S3-04.md`, and the parts of `crates/sources/**` and `crates/sources-plugins/**` the runner grants by message at launch. X-crfix-sources is running in those crates; stay inside the grant.

## The finding
- S3-04, important. Surface: plugin egress (M8-SEC-3).
- **Its detail comes from the runner by private message only.** Never put it in a file, commit message, PR body, review reply or comment. Public text names it by id, severity and surface only.

## Do
1. **Step 0:** read the detail the runner sends. Check the finding against current main and say whether it holds, with the code path. Give your design, the files, the tests and an estimate of changed lines. Message the runner and wait for `go`.
2. **Fix** with the smallest change that closes the finding. Fixes may only tighten behaviour; don't loosen anything. A change a user would notice (a default, a limit, a privacy trade-off) is a §2.19 flag: name it at step 0.
3. **Tests:**
   - a test that fails on main and passes with the fix;
   - name the tests neutrally (no mechanism in names or messages);
   - no fixed sleeps; any waits use deadlines of at least 10 s.
4. **Checks:** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and the affected crates' tests. Run the fuzz targets for the code you touch for a few minutes each, if the toolchain is present.
5. **Decisions file:** `docs/decisions/2026-12-1x-X-sec-S3-04.md` (the date you open the PR), by id, severity and surface only.

## Rules
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`. The runner merges.
- Every push to this branch waits for the runner's hygiene check, commit bodies included. Message the runner before each push.
- One PR, under 1,500 changed lines; tell the runner at step 0 if it won't fit.
