# X-filter03-fix-b: FILTER-03 fix, part 2 (blocking, child-safety core; detail held)

Runner brief, 2026-11-29. Opus, core (filter, store, pipeline, api), `/security-review` and an unanchored second read. The finding, the owner's choice, the requirements and this part's scope go to the session by message only (`docs/security/v1/README.md` §5). Nothing in this brief, the PR, commits, commit messages, code comments, test names or the decisions file describes the flaw or how the old code could be used; they say only what the code now does.

- **Starts:** in runner slot 6, right after X-filter03-fix (#1213) merged.
- **Branch:** `slice/X-filter03-fix-b` from current main. **PR title:** `X-filter03-fix-b: Track Q: FILTER-03 fix, part 2 (blocking, child-safety core; detail held)`.
- **Owns:** component level, as `runner/slices.yaml` lists. The runner narrows them by message. X-sec-S8-18 runs beside it in `crates/api/**`: touch none of its files (the runner sends the list).
- **Size:** the runner splits it at step 0 if the estimate passes about 3,000 changed lines.

## Step 0
Before building, send the runner (by message) the design: what changes, the transaction shape, the tests, any measurement plan, and the estimate. Wait for the go.

## Rules
- **Commit locally; push once,** only after your self-review and a fresh unanchored reviewer find no held detail in any commit, commit message, comment, doc, test name or PR body draft. A Stop hook asking you to push does not override this. The repo merges with merge commits, so every pushed commit lands in `main`'s history.
- **Clean history from the first push:** commits with an imperative subject and a body that says why. No WIP commits.
- **No "still open", "not in this slice", follow-up or later-work list** in any public file, commit or PR body. Follow-ups go to the runner by message only.
- Tests assert invariants in general terms; no reproducer input in tests or seeds.
- Workspace fmt, clippy `-D warnings`, `cargo test --workspace`. Condition waits of at least 10 s, no fixed sleeps. No CPU load tests or measurements 06:00Z–15:00Z.
- Follow `.claude/skills/steward/SKILL.md`. `/security-review` before ready. Message the runner `ready <PR> <full sha>`. The runner merges.
