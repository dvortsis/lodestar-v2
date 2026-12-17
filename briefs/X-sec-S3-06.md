# X-sec-S3-06: S3-06, S3-07 and S3-21 fix (blocking, importers; detail held)

Runner brief, 2026-12-17. Opus, core, security-sensitive. Slot 1. It blocks R-v1-cut and G-v1-security.

- **Branch:** `slice/X-sec-S3-06`, from current main. **PR title:** `X-sec-S3-06: <neutral title>`.
- **Owns:** `crates/sources-importers/**`, `crates/store/**`, `crates/lodestar/**` and `docs/decisions/*-X-sec-S3-06.md`. Ask the runner before editing anything else.
  - `crates/store/tests/kept_blobs.rs` is held by an open PR until the runner says it has merged. Don't edit that file.
  - The runner adds the `runner/slices.yaml` and dashboard entries; don't edit those files.
- **Never** add a dev-dependency on a `testing` feature to `crates/lodestar/Cargo.toml`. CI's feature guard fails on it.
- **Spec:** `docs/security/v1/README.md` §5, `docs/security/v1/3-sources.md` (M8-SEC-3).
- **Detail:** the runner sends the findings' detail by message. No file, commit, PR, comment, test name or code comment on any branch may hold it or hint at it (README §5).
  - Public text names each finding by id, severity and surface only, with the standard sentence: "Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)."
  - Code comments describe what the code does, not what was wrong.
  - The decisions file opens with one line naming the ids, severity and surfaces, then lists behaviours with no ids on them (pattern: `docs/decisions/2026-12-14-X-sec-S2-11.md`).
  - No contrast wording: "now", "no longer", "instead of", "before", "previous", "still", "unchanged", "replaces", "supersedes".
  - Commit subjects are neutral ("Track Q: S3-06, S3-07 and S3-21 fix"), with a body of the id/severity/surface line plus the standard sentence.
- **Step 0:** confirm each finding still holds on main (some may have been fixed under other slices; drop those and say which commit fixed them). Then reply to the runner with the plan, the file list, any new UI or CLI strings and the tests, before coding.
- **Bar:** `runner/standards.md`.
  - fmt, clippy `-D warnings`, and `cargo test` for each crate you touch.
  - The Postgres importer suite runs against a local Postgres with `LODESTAR_REQUIRE_POSTGRES=1`.
  - No fixed sleeps: wait for a condition, with a deadline of at least 10 s.
  - Run `/security-review` on the diff, then a fresh self-review.
  - Send the runner the head before every push, and push once per round.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
