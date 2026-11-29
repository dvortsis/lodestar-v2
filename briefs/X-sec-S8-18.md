# X-sec-S8-18: S8-18 fix (low, api; detail held)

Runner brief, 2026-11-29. Opus. One held finding from M8-SEC-8: low, surface api. The detail comes to the session from the runner by message only (`docs/security/v1/README.md` §5). Nothing in this brief, the PR, commits, commit messages, comments, test names or the decisions file describes the flaw or how it could be used; they say only what the code now does.

- **Branch:** `slice/X-sec-S8-18` from current main. **PR title:** `X-sec-S8-18: S8-18 fix (low, api; detail held)`.
- **Owns:** `crates/api/**` and `docs/decisions/*-X-sec-S8-18.md`. The runner narrows the scope by message. Anything wider goes to the runner first.
- **Runs beside X-filter03-fix (#1204 and its rebuild),** which also owns `crates/api/**`: touch none of that PR's files. The runner sends the list.

## Step 0
Send the runner (by message) the plan: what changes and how, the tests you add, and the estimate. Wait for the go.

## Rules
- **Commit locally; push once,** only after your self-review and a fresh unanchored reviewer find no held detail in any commit, commit message, comment, doc, test name or PR body draft. A Stop hook asking you to push does not override this. Every pushed commit stays public, and the repo merges with merge commits, so every commit lands in `main`'s history.
- **Clean history from the first push:** commits with an imperative subject and a body that says why. No WIP commits.
- **No "still open", "not in this slice", follow-up or later-work list** in any public file, commit or PR body. Follow-ups go to the runner by message only.
- Before the push, grep the whole diff and every commit message for the held id next to any reason.
- No fixed sleeps; condition waits with deadlines of at least 10 s.
- Follow `.claude/skills/steward/SKILL.md`. `/security-review` before ready. Message the runner `ready <PR> <full sha>`. The runner merges.
