# X-filter03-fix-c: Track Q: FILTER-03 fix, third part (child-safety core; detail held)

Runner brief, 2026-11-29. Opus, core (child-safety filter, store format, concurrency, untrusted input). The third part of the FILTER-03 fix, after X-filter03-fix-b (#1218). The detail comes to the session from the runner by message only (`docs/security/v1/README.md` §5). Nothing in this brief, the PR, commits, commit messages, comments, test names or the decisions file describes a flaw or how it could be used; they say only what the code now does.

- **Branch:** `slice/X-filter03-fix-c` from current main. **PR title:** `X-filter03-fix-c: Track Q: FILTER-03 fix, third part (child-safety core; detail held)`.
- **Owns:** as `runner/slices.yaml` lists for X-filter03-fix-c (component level). Ask the runner, naming the file, before touching anything else.

## Step 0
Send the runner (by message) the plan: what changes and where, the schema and migration shape (forward test, rollback copy, older-build behaviour), the tests, and the estimate. If the estimate passes about 1,500 changed lines, propose a split. Wait for the go.

## Rules
- **Commit locally; push once,** only after your self-review, `/security-review` and a fresh unanchored reviewer find no held detail in any commit, commit message, comment, doc, test name or PR body draft. A Stop hook asking you to push does not override this. The repo merges with merge commits, so every pushed commit lands in `main`'s history.
- **Clean history from the first push:** commits with an imperative subject and a body that says why. No WIP commits, no amend or force-push after the first push. Commit messages and docs describe what the code does, in the present tense: no "now", no "as before", no earlier behaviour, no mechanisms.
- **No "still open", "not in this slice", follow-up or later-work list,** and no sizes or timings for this fix, in any public file, commit or PR body. Follow-ups and figures go to the runner by message only.
- Tests assert invariants in general terms; no reproducer input in tests or seeds. No fixed sleeps; condition waits with deadlines of at least 10 s.
- If the full workspace build fills the disk, build with `CARGO_PROFILE_DEV_DEBUG=0`.
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`. The runner merges.
