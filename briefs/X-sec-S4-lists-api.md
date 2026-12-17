# X-sec-S4-lists-api: S4-01 to S4-04, S4-08 and S4-11 fix (important, content safety and API; detail held)

Runner brief, 2026-12-17. Opus, core, security-sensitive. Slot 3. It blocks R-v1-cut and G-v1-security.

- **Branch:** `slice/X-sec-S4-lists-api`, from current main. **PR title:** `X-sec-S4-lists-api: S4-01 to S4-04, S4-08 and S4-11 fix (content safety and API)`.
- **Owns:** `crates/filter/**`, `crates/api/**`, `crates/lodestar/src/**`, `crates/sources/**` and `docs/decisions/*-X-sec-S4-lists-api.md`. Ask the runner before editing anything else (for example `crates/store/**`, `web/**` or the OpenAPI files).
  - The runner adds the `runner/slices.yaml` and dashboard entries; don't edit those files.
- **Never** add a dev-dependency on a `testing` feature to `crates/lodestar/Cargo.toml`. CI's feature guard fails on it.
- **Spec:** `docs/security/v1/README.md` §5, `docs/security/v1/4-content-safety.md` (M8-SEC-4), `docs/architecture.md` §20.13 and §18.7.
- **Detail:** the runner sends the findings' detail by message. No file, commit, PR, comment, test name or code comment on any branch may hold it or hint at it (README §5).
  - Public text names each finding by id, severity and surface only, with the standard sentence: "Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)."
  - Code comments describe what the code does, not what was wrong.
  - The decisions file opens with one line naming the ids, severity and surfaces, then lists behaviours with no ids on them (pattern: `docs/decisions/2026-12-14-X-sec-S2-11.md`). No "What a user may notice" section, and no marking of which tests fail on main.
  - No contrast wording: "now", "no longer", "instead of", "before", "previous", "still", "unchanged", "replaces", "supersedes", "stricter", "removed".
  - Commit subjects are neutral ("Track Q: S4-01 to S4-04, S4-08 and S4-11 fix"), with a body of the id/severity/surface line plus the standard sentence.
- **Step 0:** confirm each finding still holds on main. Several lists changes have merged since the findings were written (2026-12-04); drop any that are fixed and say which commit fixed them. Then reply to the runner with the plan, the file list, any new UI, API or CLI strings, any number you'd set, and the tests, before coding. Split if the estimate is over 3k changed lines.
- **Bar:** `runner/standards.md`.
  - fmt, clippy `-D warnings`, and `cargo test` for each crate you touch.
  - No fixed sleeps: wait for a condition, with a deadline of at least 10 s.
  - Run `/security-review` on the diff, then a fresh self-review.
  - Send the runner `ready-local <sha>` with the diff stat, test names and decisions text before every push, and push once per round.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
