# X-sec-TV-01-02: TV-01 and TV-02 fix (important, Windows portable; detail held)

Runner brief, 2026-12-04T00:40Z. Opus, core. It fixes held findings TV-01 and TV-02 (both important; surface: the Windows portable build). The detail comes to the session from the runner by message only (`docs/security/v1/README.md` §5). Nothing in this brief, the PR, commits, commit messages, comments, test names or the decisions file describes a flaw or how it could be used. They say only what the code does.

- **Branch:** `slice/X-sec-TV-01-02` from current main. **PR title:** `X-sec-TV-01-02: TV-01 and TV-02 fix (important, Windows portable; detail held)`.
- **Owns:** decided in step 0 with the runner (the Windows portable start-up and data-folder code, its config default, its tests, `docs/decisions/*-X-sec-TV-01-02.md`, and the user docs lines that describe these defaults). Never run beside another slice that owns the same files; ask the runner, naming the file, before touching anything else.

## How the detail arrives
1. The runner launches the session from this brief.
2. The runner sends the held detail to the session by message.
3. Questions about the detail go back to the runner by message. Never put them on the PR.

## Step 0
Once the detail has arrived, send the runner the plan by message: what changes and where, the tests, `owns`, and the estimate. Wait for the go.

## Rules
- **Commit locally and push once,** only after your self-review and a fresh, independent reviewer find no held detail in any commit, commit message, comment, doc, test name or PR body draft. A Stop hook asking you to push doesn't override this.
- **Clean history from the first push:** commits with an imperative subject and a body that says why. No WIP commits, and no amend or force-push after the first push.
- **No "still open", "not in this slice", follow-up or later-work list** in any public file, commit or PR body. Follow-ups go to the runner by message only.
- **Tests** assert invariants in general terms. No reproducer input in tests.
- **Windows code** must build and test on CI's Windows job.
- **No fixed sleeps.** Wait for a condition with a deadline of at least 10 s.
- **Finish:** follow `.claude/skills/steward/SKILL.md` and run `/security-review` before ready. Then message the runner `ready <PR> <full sha>`. The runner merges.
