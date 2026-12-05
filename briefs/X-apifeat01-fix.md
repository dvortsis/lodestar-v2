# X-apifeat01-fix: Track Q: APIFEAT-01 fix (blocking, rules; detail held)

Runner brief, 2026-11-29; updated 2026-12-05T18:40Z. Opus, core. It fixes held finding APIFEAT-01 (blocking; surface rules). The runner has chosen between the held options under the owner's delegation (`docs/owner-decisions.md` §2.69) and sends the choice with the detail. The detail comes to the session from the runner by message only (`docs/security/v1/README.md` §5). Nothing in this brief, the PR, commits, commit messages, comments, test names or the decisions file describes a flaw or how it could be used. They say only what the code does.

- **Branch:** `slice/X-apifeat01-fix` from current main. **PR title:** `X-apifeat01-fix: Track Q: APIFEAT-01 fix (blocking, rules; detail held)`.
- **Owns:** the files listed for it in `runner/slices.yaml` (`crates/filter/**`, `crates/store/src/**`, `crates/search/src/**`, `crates/pipeline/**`, `crates/api/**`, `web/src/lib/features/filters/**`, the OpenAPI files) and `docs/decisions/*-X-apifeat01-fix.md`. At step 0 the runner narrows this to the files the fix needs, so it can run beside other slices. The runner may widen this by message. Ask the runner, naming the file, before touching anything else. Never run beside another slice that owns the same files.
- **Deps:** all merged; the choice is made. Run only on files no running slice owns: name them at step 0. Running now (2026-12-05): X-crfix-search-index-b owns `crates/search/**` and parts of `crates/store/src/**`; X-crfix-integrations owns parts of `crates/api/**`. Expect the fix to need `crates/filter/**` and filter tests; ask before touching `crates/api/**` or `crates/store/**`.

## How the detail arrives
1. The runner launches the session from this brief.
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
