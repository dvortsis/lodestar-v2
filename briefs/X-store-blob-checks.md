# X-store-blob-checks: Track Q S6-25 fix

Runner brief, 2026-12-18. Opus, core (store, untrusted input). Slot 3.

Track Q finding S6-25 (important). Surface: the store (M8-SEC-6). The runner sends the detail, the owned files and the plan by message only. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5).

- **Branch:** `slice/X-store-blob-checks`. **PR title:** `X-store-blob-checks: Track Q S6-25 fix (store)`.
- **Owns:** the files the runner's message names, and `docs/decisions/*-X-store-blob-checks.md`. Other slices hold other files in `crates/store`. Ask the runner before editing anything else.
- **Step 0:** read the runner's message, and send the runner your plan before coding.
- **Public text:** id, severity and surface only. Test names stay neutral, and code comments say what the code does.
- **Bar:** `runner/standards.md`. fmt, clippy `-D warnings`, `cargo test -p lodestar-store`. Run `/security-review` on the change.
- **Process:** follow `.claude/skills/steward/SKILL.md`. Send `ready-local` with the diff stat, test names and decisions text before the first push, then `ready <PR> <full sha>`. The runner merges.
