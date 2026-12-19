# X-sec-PURGE-H1-H5: Track Q fix

Track Q fix slice for held findings PURGE-H1 (blocking), PURGE-H2 (important), PURGE-H3 (polish), PURGE-H4 (important) and PURGE-H5 (polish), found by the M8-PURGE audit. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). The runner sends the detail by message; it never goes in a file, commit, PR, comment or test name.

- **Branch:** `slice/X-sec-PURGE-H1-H5` from the latest `main`. PR title `X-sec-PURGE-H1-H5: PURGE-H1 to H5 fix`.
- **Model:** Opus (core, store, untrusted state). A fresh Opus reviewer and /security-review before ready.
- **Owns (the runner confirms at step 0):** `crates/store/src/unverified.rs` (the source purge stages and preview), `crates/store/src/sources.rs`, the store's import and insights tables as they relate to a source purge, the API sources listing used for key scope, their tests, and `docs/decisions/2026-12-19-X-sec-PURGE-H1-H5.md`. Not `crates/store/src/pairs.rs`, `crates/store/src/filter.rs`, `crates/store/src/rules.rs`, `crates/store/src/lib.rs` or `crates/pipeline/**` without a runner grant (other slots hold them).
- **Rules for held work:**
  - Commit subjects are "Track Q: PURGE-H1 to H5 fix".
  - The PR body says what the code does now, in general terms, plus "Fresh reviewers' blocking and important findings are addressed".
  - Tests assert the purge invariant in general terms. Exact-input repros wait for the post-release follow-up.
  - Test names stay neutral.
  - No contrast words (now, as before, no longer, previous, unchanged, still, instead of, supersedes, replaces, removed, stricter).
  - Every push waits for the runner's hygiene review of the public text.
- **Step 0:** read the runner's message, then reply with a plan (approach per finding, owns, test plan, size). Write no code before the ruling.
- **Coordinate:** M8-PURGE (slot 5) owns `crates/api/tests/purge_audit.rs` and `docs/gates/v1/audits/purge.md`; don't edit them.
- Follow `.claude/skills/steward/SKILL.md`. The runner merges.
