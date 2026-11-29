# X-filter03-leftovers: Track Q: FILTER-03 follow-up (child-safety core; detail held)

Runner brief, 2026-11-29. Opus, core. It fixes the FILTER-03 follow-up (child-safety core). The detail comes to the session from the runner by message only (`docs/security/v1/README.md` §5). Nothing in this brief, the PR, commits, commit messages, comments, test names or the decisions file describes a flaw or how it could be used. They say only what the code does.

- **Branch:** `slice/X-filter03-leftovers` from current main. **PR title:** `X-filter03-leftovers: Track Q: FILTER-03 follow-up (child-safety core; detail held)`.
- **Owns:** the files listed for it in `runner/slices.yaml` (`crates/filter/**`, `crates/store/src/**`, `crates/search/src/**`, `crates/pipeline/**`, `crates/api/**`, `web/src/lib/features/filters/**`, the OpenAPI files) and `docs/decisions/*-X-filter03-leftovers.md`. The runner may widen this by message. Ask the runner, naming the file, before touching anything else. Never run beside another slice that owns the same files.
- **Deps:** X-filter03-fix-c (#1226), merged. Waits for X-sec-S8-29-31 and X-sec-S5-01 to merge, which share its files.

## How the detail arrives
1. Duet launches the session from this brief and records its `session` id on the coordination issue.
2. The runner sends the held detail to that session by message.
3. Questions about the detail go back to the runner by message. Never put them on the PR or the issue.

## Step 0
Once the detail has arrived, send the runner (by message) the plan: what changes and where, the tests, and the estimate. Wait for the go.

## Rules
- **Commit locally and push once,** only after your self-review and a fresh, independent reviewer find no held detail in any commit, commit message, comment, doc, test name or PR body draft. A Stop hook asking you to push doesn't override this. The repo merges with merge commits, so every pushed commit lands in `main`'s history.
- **Clean history from the first push:** commits with an imperative subject and a body that says why. No WIP commits, and no amend or force-push after the first push.
- **No "still open", "not in this slice", follow-up or later-work list** in any public file, commit or PR body. Follow-ups go to the runner by message only.
- **Tests** assert invariants in general terms. No reproducer input in tests or seeds.
- **Windows code** must build and test on CI's Windows job.
- **No fixed sleeps.** Wait for a condition with a deadline of at least 10 s.
- **Disk:** if the full workspace build fills the disk, build with `CARGO_PROFILE_DEV_DEBUG=0`.
- **Finish:** follow `.claude/skills/steward/SKILL.md` and run `/security-review` before ready. Then message the runner `ready <PR> <full sha>`. The runner merges.
