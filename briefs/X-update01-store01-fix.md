# X-update01-store01-fix: held fix for UPDATE-01, STORE-01 and UPDATE-05

Runner brief, 2026-12-13. Opus, core. Fresh Opus review plus /security-review.

- **Who decided:** the owner gave orchestration back to the runner (2026-12-13, "Continue as the orchestrator with up to 4 slots"). This slice is the last blocking held fix that R-sec-cut, the security release for v0.5.1 users, waits on (owner-decisions §2.107, item 67).
- **Slice:** read its `runner/slices.yaml` entry on main. The entry stays as it is: don't add or edit one.
- **Branch:** `slice/X-update01-store01-fix` from current `main`.
- **PR title (exact):** `X-update01-store01-fix: Track Q: UPDATE-01, STORE-01, UPDATE-05 fix`
- **Owns:** as the entry (component level: `crates/lodestar/src/update/**`, `crates/lodestar/src/cli/**`, `crates/store/src/**`, `crates/lodestar/tests/**`, `docs/decisions/*-X-update01-store01-fix.md`). WK-G runs beside you and adds `crates/lodestar/tests/cluster_gate.rs`: don't touch that file. X-aud-upgrade-v051 waits for you (it shares `crates/lodestar/tests`).

## The findings
- UPDATE-01 (blocking), STORE-01 (blocking) and UPDATE-05 (important): surface "update rollback and store restore".
- **Their detail comes from the runner by private message only.** Never put it in a file, commit message, PR body, review reply or comment. Public text names them by id, severity and surface only.

## Do
1. **Step 0:** read the detail the runner sends. Check each finding against current main. For each finding, say whether it still holds, with the code path, and give your plan and test list. Message the runner and wait for `go`.
2. **Fix** with the smallest change that closes each finding, as the runner's message describes.
3. **Tests:**
   - each finding gets a test that fails on main and passes with the fix;
   - name the tests neutrally (no mechanism in names or messages);
   - no fixed sleeps; any waits use deadlines of at least 10 s.
4. **Checks:** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and the affected crates' tests.
5. **Decisions file:** `docs/decisions/2026-12-13-X-update01-store01-fix.md`, by id, severity and surface only.

## Rules
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`. The runner merges.
- Every push to this branch waits for the runner's hygiene check. Message the runner before each push.
