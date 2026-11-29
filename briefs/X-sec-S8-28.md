# X-sec-S8-28: S8-28 fix (blocking, store and update; detail held)

Runner brief, 2026-11-29. Opus, core (update engine, store restore), concurrency and on-disk state. One held finding from M8-SEC-8: blocking, surfaces store and update. The detail comes to the session from the runner by message only (`docs/security/v1/README.md` §5). Nothing in this brief, the PR, commits, commit messages, comments, test names or the decisions file describes the flaw or how it could be used; they say only what the code now does.

- **Branch:** `slice/X-sec-S8-28` from current main. **PR title:** `X-sec-S8-28: S8-28 fix (blocking, store and update; detail held)`.
- **Owns:** `crates/lodestar/src/update/**` and `docs/decisions/*-X-sec-S8-28.md`. `crates/store/src/**` is in the slice's component owns, but X-filter03-fix-b is changing the store now: ask the runner before touching any store file, and name it.

## Step 0
Send the runner (by message) the plan: what changes on each path and how, the transaction and failure shape, the tests (Linux and Windows), and the estimate. Wait for the go.

## Rules
- **Commit locally; push once,** only after your self-review and a fresh unanchored reviewer find no held detail in any commit, commit message, comment, doc, test name or PR body draft. A Stop hook asking you to push does not override this. The repo merges with merge commits, so every pushed commit lands in `main`'s history.
- **Clean history from the first push:** commits with an imperative subject and a body that says why. No WIP commits.
- **No "still open", "not in this slice", follow-up or later-work list** in any public file, commit or PR body. Follow-ups go to the runner by message only.
- Tests assert invariants in general terms; no reproducer input in tests or seeds.
- Windows code must build and test on CI's Windows job. No fixed sleeps; condition waits with deadlines of at least 10 s.
- Follow `.claude/skills/steward/SKILL.md`. `/security-review` before ready. Message the runner `ready <PR> <full sha>`. The runner merges.
