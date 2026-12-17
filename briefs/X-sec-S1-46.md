# X-sec-S1-46: S1-46 fix (important; detail held)

Runner brief, 2026-12-17. Opus, core, security-sensitive. Slot 3. It blocks G-v1-security.

- **Branch:** `slice/X-sec-S1-46`, from current main (after X-sec-S1-25 merged). **PR title:** `X-sec-S1-46: <neutral title>`.
- **Owns:** `crates/metainfo/**`, `crates/filter/**`, `crates/pipeline/**` and `docs/decisions/*-X-sec-S1-46.md`. Ask the runner for any other grant (`crates/store/**` is reserved for the blocking held fixes queued next) before editing that file. The runner adds the `runner/slices.yaml` and dashboard entries; don't edit those files.
- **Never** add a dev-dependency on a `testing` feature to `crates/lodestar/Cargo.toml`. CI's feature guard fails on it.
- **Spec:** `docs/security/v1/README.md` §5, `docs/security/v1/1-network.md` (M8-SEC-1), `docs/decisions/2026-12-14-X-sec-S1-25.md` (merged just before this slice, in the same area).
- **Detail:** the runner sends the finding's detail by message. No file, commit, PR, comment, test name or code comment on any branch may hold it or hint at it (README §5).
  - Public text names the finding by id, severity and surface only, with the standard sentence: "Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)."
  - Code comments describe what the code does, not what was wrong.
  - The decisions file opens with one line naming the id, severity and surface, then lists behaviours with no ids on them, and lists tests plainly (pattern: `docs/decisions/2026-12-14-X-sec-S2-11.md`).
  - No contrast wording: "now", "no longer", "instead of", "before", "previous", "still", "unchanged", "replaces".
  - Commit subject: `Track Q: S1-46 fix`, with a body of the id line and the §5 sentence.
- **Step 0:** confirm the finding on main, then reply to the runner with the plan, the file list and the tests, before coding.
- **Bar:** `runner/standards.md`.
  - fmt, clippy `-D warnings`, and `cargo test` for each crate you touch; property tests or fuzz seeds for parser changes (metainfo is an untrusted-input parser).
  - The bench dataset test (`lodestar-bench --test dataset`) and the PG importer suite if store or import behaviour changes.
  - No fixed sleeps: wait for a condition, with a deadline of at least 10 s.
  - Run `/security-review` on the diff, then a fresh self-review.
  - Send the runner the head before every push, and push once per round.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
