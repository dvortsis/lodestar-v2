# X-pair-keys: a keyed format for the hybrid swarm pairs

Store format work on `swarm_pairs` (schema V19, `crates/store/src/pairs.rs`, `docs/decisions/2026-11-29-X-filter03-fix-c.md`). The runner sends the design goal by message. Core, on-disk format and the filter's hold reach: Opus.

- **Branch:** `slice/X-pair-keys` from the latest `main`. PR title `X-pair-keys: <title>`.
- **Model:** Opus. A fresh Opus reviewer and /security-review before ready.
- **Constraint:** a hold under either hash of a pair must keep reaching the other, on every write path, delete and release (`pairs.rs`'s module doc), with no change in which torrents a hold covers.
- **Owns (the runner confirms at step 0):** `crates/store/src/pairs.rs`, `crates/store/src/pair_tests.rs`, `crates/store/tests/swarm.rs`, the migration in `crates/store/src/schema.rs` (next free number at push time), and `docs/decisions/<date>-X-pair-keys.md`. Name every other caller you need to touch (`filter.rs`, `snapshots.rs`, `workers.rs`, `list_pending.rs`, `crates/pipeline/**`): other slots hold several of them, so code waits for the runner's grant.
- **Step 0:** read the runner's message, then reply with:
  - the format and its migration (including existing rows and snapshots);
  - how each caller changes;
  - rollback tolerance;
  - the cost on the hold-check path (X-rejudge-parallel measured it);
  - owns, test plan and size.

  Write no code before the ruling.
- **Rules:** test names and public text describe the format in general terms. Every push waits for the runner's review of the public text.
- Follow `.claude/skills/steward/SKILL.md`. Send `ready-local` before the first push. The runner merges.
