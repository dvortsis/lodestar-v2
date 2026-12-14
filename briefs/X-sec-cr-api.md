# X-sec-cr-api: held fix for APISEC-02 and APISEC-03

Runner brief, 2026-12-14. Opus, core. Fresh Opus review plus /security-review.

- **Who decided:** the runner, building again on the owner's word (2026-12-13, "Continue as the orchestrator with up to 4 slots"). The code review (area 07, API security) held these findings.
- **Slice:** the runner adds its `runner/slices.yaml` entry in a records PR. Don't add or edit one.
- **Branch:** `slice/X-sec-cr-api` from current `main`.
- **PR title (exact):** `X-sec-cr-api: Track Q: APISEC-02, APISEC-03 fix`
- **Owns (component level):** `docs/decisions/*-X-sec-cr-api.md`, and the parts of `crates/api/**`, `crates/lodestar/**`, `web/src/lib/features/settings/**`, `web/src/lib/api/openapi.json` and `web/src/lib/api/schema.d.ts` the runner grants by message at launch. X-sec-S3-01-08 is running in `crates/api` beside you; stay inside the grant.

## The findings
- APISEC-02, important. Surface: the web server and API (code review, area 07).
- APISEC-03, important. Surface: sign-in (code review, area 07).
- **Their detail comes from the runner by private message only.** Never put it in a file, commit message, PR body, review reply or comment. Public text names them by id, severity and surface only.

## Do
1. **Step 0:** read the detail the runner sends. Check each finding against current main and say whether it holds, with the code path. Give your design, the files, the tests and an estimate of changed lines. Message the runner and wait for `go`.
2. **Fix** with the smallest change that closes each finding. Fixes may only tighten behaviour; don't loosen anything. A change a user would notice (a request refused, a new setting, a new limit) is a §2.19 flag: name it at step 0, with how a user on a typical home setup is affected.
3. **Tests:**
   - each finding gets a test that fails on main and passes with the fix;
   - name the tests neutrally (no mechanism in names or messages);
   - no fixed sleeps; any waits use deadlines of at least 10 s.
4. **Checks:** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and the affected crates' tests. If the API's schema, a setting or UI text changes, regenerate `openapi.json` and `schema.d.ts` and run the web checks (`npm run check`, `npx vitest run`, `npm run build`, `npm run size:ci`).
5. **Decisions file:** `docs/decisions/2026-12-1x-X-sec-cr-api.md` (the date you open the PR), by id, severity and surface only.

## Rules
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`. The runner merges.
- Every push to this branch waits for the runner's hygiene check, commit bodies included. Message the runner before each push.
- One PR, under 1,500 changed lines; tell the runner at step 0 if it won't fit.
