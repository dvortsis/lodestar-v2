# X-sec-S8-39: S8-39 fix (important, content safety; detail held)

Runner brief, 2026-12-19Z. Held finding S8-39 (important; surface content safety). The owner decided it on 2026-12-04 (queue item 55, `docs/owner-decisions.md` §2.103). The detail comes from the runner by private message only (`docs/security/v1/README.md` §5).

## Rules
- Read `CLAUDE.md`, `runner/standards.md` and `.claude/skills/steward/SKILL.md`.
- Held finding: commit subjects are `Track Q: S8-39 fix`. The PR title is `X-sec-S8-39: S8-39 fix (important, content safety; detail held)`. Public text (commits, PR body, decisions file, test names, comments) gives the id, severity and surface only and states the behaviour as a feature, never the flaw. Every push waits for the runner's hygiene review.
- Step 0 first: send the runner your plan (files, tests, migration if any) and wait for approval.
- Branch `slice/X-sec-S8-39` only once #1587 has merged (it shares store files). Bring in main then.

## Owns (narrowed by the runner)
- `crates/store/src/**` (the filter purge and the snapshot purge paths named in the private detail)
- `crates/store/tests/**`
- `docs/decisions/*-X-sec-S8-39.md`

Anything else needs a grant at step 0.

## Done when
- The behaviour in the private detail holds in the live store and in every snapshot the purge covers, with tests.
- `cargo fmt --check`, workspace clippy `-D warnings`, `cargo test -p lodestar-store` green.
- A fresh Opus review and a security pass find no blocking or important issue.
