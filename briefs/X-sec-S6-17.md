# X-sec-S6-17: S6-17 and S6-24 fix (important, the companion manager; detail held)

Runner brief, 2026-12-15. Opus, core, security-sensitive. Slot 3.

- **Branch:** `slice/X-sec-S6-17`, from current main. **PR title:** `X-sec-S6-17: <neutral title>`.
- **Owns:** `crates/companions/**`, `docs/decisions/*-X-sec-S6-17.md`. Ask the runner for any grant before editing another file. The `runner/slices.yaml` entry and dashboard placement exist (runner records r59); don't edit those files.
- **Spec:** `docs/security/v1/README.md` §5, `docs/security/v1/6-cluster.md` (M8-SEC-6, #1501), the companion decisions (`docs/plan/2026-11-06-v06-companions.md`).
- **Detail:** the runner sends the findings' detail by message. No file, commit, PR, comment, test name or code comment on any branch may hold it or hint at it (README §5). Public text names the findings by id, severity and surface only, with the standard sentence: "Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)." Code comments describe what the code does, not what was wrong. The decisions file opens with one line naming the ids, severity and surface, then lists behaviours with no ids on them (pattern: `docs/decisions/2026-12-14-X-sec-S2-11.md`). No contrast wording ("now", "no longer", "instead of", "before", "previous", "still", "unchanged", "replaces").
- **Step 0:** reply to the runner with the plan, the file list and the tests, before coding.
- **Bar:** `runner/standards.md`; fmt, clippy `-D warnings`, `cargo test -p lodestar-companions` (and any crate you touch), on Linux; Windows and macOS builds must still compile (cfg-gate platform code); no fixed sleeps (wait for a condition, deadline at least 10 s); `/security-review` on the diff; a fresh self-review. Send the runner the head before every push after the first; one push per round.
- **Process:** `.claude/skills/steward/SKILL.md`; message the runner `ready <PR> <full sha>`. The runner merges.
