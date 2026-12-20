# X-sec-S8-37: S8-37 fix (important, store; detail held)

Runner brief, 2026-12-20Z. Held finding S8-37 (important; surface store). The owner decided it on 2026-12-04 (queue item 55, `docs/owner-decisions.md` §2.103). The detail and the owner's ruling come from the runner by private message only (`docs/security/v1/README.md` §5).

## Rules
- Read `CLAUDE.md`, `runner/standards.md` and `.claude/skills/steward/SKILL.md`.
- Held finding: commit subjects are `Track Q: S8-37 fix`. The PR title is `X-sec-S8-37: S8-37 fix (important, store; detail held)`. Public text (commits, PR body, decisions file, test names, comments, user guide) gives the id, severity and surface only and states the behaviour as a feature, never the flaw. Every push waits for the runner's hygiene review.
- Step 0 first: send the runner your plan (files, tests, any user-guide change) and wait for approval.
- Branch `slice/X-sec-S8-37` from current main.

## Owns
- `crates/lodestar/src/cli/**` and the purge-tick wiring in `crates/lodestar/src/**` that the plan names at step 0
- `crates/store/src/**` (the snapshot purge paths)
- `crates/store/tests/**`
- `docs/user/03-keep-lodestar-safe.md`, the backup section only
- `docs/decisions/*-X-sec-S8-37.md`

Anything else needs a grant at step 0.

## Done when
- The behaviour in the private ruling holds, with tests on Unix and Windows paths where they differ.
- `cargo fmt --check`, workspace clippy `-D warnings`, `cargo test -p lodestar-store -p lodestar` green; the user-docs gates if the guide changes.
- A fresh Opus review and a security pass find no blocking or important issue.
