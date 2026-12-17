# X-sec-S1-46b: S1-46 follow-up (important, store and metainfo; detail held)

Runner brief, 2026-12-17. Opus, core, security-sensitive (stored untrusted input, on-disk format). Slot 1. It blocks G-v1-security.

- **Branch:** `slice/X-sec-S1-46b`, from current main. **PR title:** `X-sec-S1-46b: <neutral title>`.
- **Owns:** `crates/store/**` except `crates/store/src/subscriptions.rs`, `schema.rs` and `snapshots.rs` (X-sec-S4-lists-api holds those; ask the runner if a migration is needed), plus `crates/metainfo/**` where a store change needs it, and `docs/decisions/*-X-sec-S1-46b.md`. Ask the runner before editing anything else; the runner adds the `runner/slices.yaml` and dashboard entries.
- **Spec:** `docs/security/v1/README.md` §5, `docs/security/v1/1-network.md` (M8-SEC-1), `docs/decisions/2026-12-17-X-sec-S1-46.md`.
- **Detail:** the runner sends the detail by message. No file, commit, PR, comment, test name or code comment on any branch may hold it or hint at it (README §5).
  - Public text names the finding by id, severity and surface only, with the standard sentence: "Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)."
  - Code comments describe what the code does, not what was wrong.
  - The decisions file opens with one line naming the id, severity and surface, then lists behaviours.
  - No contrast wording: "now", "no longer", "instead of", "before", "previous", "still", "unchanged", "replaces", "supersedes".
  - Commit subjects are neutral ("Track Q: S1-46 follow-up"), with a body of the id/severity/surface line plus the standard sentence.
  - Exact-input repro tests go to the runner as patches by message, never on the branch.
- **Step 0:** confirm each item holds on main. Then reply to the runner with the plan, the file list, any migration, the numbers and the tests, before coding.
- **Bar:** `runner/standards.md`.
  - fmt, clippy `-D warnings`, `cargo test -p lodestar-store` and `-p lodestar-metainfo`.
  - Property tests for any reading or re-encoding logic; a schema or archive format change carries a migration test.
  - If a dependency changes, check `fuzz/Cargo.lock` (CI runs it `--locked`).
  - No fixed sleeps. Run `/security-review`, then a fresh self-review.
  - Send the runner `ready-local <sha>` (diff stat, test names, decisions text) before every push.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
