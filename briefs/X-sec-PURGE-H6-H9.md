# X-sec-PURGE-H6-H9: Track Q fix

Track Q fix slice for held findings PURGE-H6 (important), PURGE-H7 (important), PURGE-H8 (polish) and PURGE-H9 (important), found by the M8-PURGE-b audit and the #1574 review. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). The runner sends the detail by message; it never goes in a file, commit, PR, comment or test name.

- **Branch:** `slice/X-sec-PURGE-H6-H9` from the latest `main`, after #1573 merges (it holds a line in a file this slice needs). PR title `X-sec-PURGE-H6-H9: PURGE-H6 to H9 fix`.
- **Model:** Opus (core, store, on-disk state). A fresh Opus reviewer and /security-review before ready.
- **Owns (the runner confirms at step 0):** the store's snapshot pass and restore-copy purge, the deletion journal, the store's import commit path, the purge paths that feed the journal, their tests, and `docs/decisions/<date>-X-sec-PURGE-H6-H9.md`. Name the exact files at step 0. Not `crates/store/src/rules.rs`, `crates/store/src/pairs.rs` or `crates/pipeline/**` without a runner grant (other slots hold them).
- **Rules for held work:**
  - Commit subjects are "Track Q: PURGE-H6 to H9 fix".
  - The PR body says what the code does, in general terms, plus "Fresh reviewers' blocking and important findings are addressed".
  - Tests assert the purge invariant in general terms. Exact-input repros wait for the post-release follow-up.
  - Test names stay neutral.
  - No contrast words (now, as before, no longer, previous, unchanged, still, instead of, supersedes, replaces, removed, stricter).
  - Every push waits for the runner's hygiene review of the public text.
- **Step 0:** read the runner's message, then reply with a plan: the approach per finding, any on-disk change and its migration, owns, the test plan and the size. Write no code before the ruling.
- **Coordinate:** M8-PURGE-b (slot 5) owns `crates/api/tests/purge_audit_b.rs`, `crates/api/tests/support/purge.rs` and `docs/gates/v1/audits/purge.md`; don't edit them.
- Follow `.claude/skills/steward/SKILL.md`. The runner merges.
