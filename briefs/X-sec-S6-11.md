# X-sec-S6-11: S6-11, S6-12 and S6-23 fix (blocking, cluster; detail held)

Runner brief, 2026-12-15. Opus, core, security-sensitive. Slot 4.

- **Branch:** `slice/X-sec-S6-11`, from current main. **PR title:** `X-sec-S6-11: <neutral title>`.
- **Owns:** `crates/cluster/**`, `docs/decisions/*-X-sec-S6-11.md`. Ask the runner for any grant before editing another file. Add this slice's own `runner/slices.yaml` entry and a `runner/dashboard.yaml` placement next to the other held fixes; nothing else in those files.
- **Spec:** `docs/security/v1/README.md` §5, `docs/security/v1/6-cluster.md` (M8-SEC-6, #1501), architecture §19.
- **Detail:** the runner sends the findings' detail by message. No file, commit, PR, comment, test name or code comment on any branch may hold it or hint at it (README §5). Public text names the findings by id, severity and surface only, with the standard sentence: "Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)." Code comments describe what the code does, not what was wrong.
- **Step 0:** reply to the runner with the plan, the file list and the tests, before coding.
- **Bar:** `runner/standards.md`; fmt, clippy `-D warnings`, `cargo test -p lodestar-cluster` (and any crate you touch); no fixed sleeps (wait for a condition, deadline at least 10 s); `/security-review` on the diff; a fresh self-review. Every push waits for the runner's hygiene check: send the runner the head before pushing anything beyond the first push, and keep pushes to one per round.
- **Process:** `.claude/skills/steward/SKILL.md`; message the runner `ready <PR> <full sha>`. The runner merges.
