# M8-PURGE-b: the purge and isolation audit, part 2
**Model:** Opus. **Branch:** `slice/M8-PURGE-b`, from main at or after #1570's merge. **PR title:** `M8-PURGE-b: <title>`.

## What
Part 2 of the audit that #1570 began. It covers the scope `docs/decisions/2026-12-19-M8-PURGE.md` ("Scope") left to this part:
- the purge by worker (WK-12, WK-13);
- snapshot and migration-snapshot purge and expiry;
- quarantine expiry;
- the `secure_delete` and WAL byte scans.

It adds its rows to `docs/gates/v1/audits/purge.md`, with the same method and format as part 1.

## Spec
- The M8-PURGE brief (`briefs/M8-PURGE.md`): its Spec, Rules for findings and Process all apply unchanged.
- Part 1's decisions file and audit file, for the method: the marker word, absence checked before and after the index catches up, a vacuity check, and existing tests cited rather than repeated.
- WK-12 and WK-13's decisions files; `docs/owner-decisions.md` §2.16, §2.17 and §2.21 (the 30/90-day limits); architecture §18.1 and §18.9.

## Owns
- New test files for this part (name them at step 0; a new file beside `crates/api/tests/purge_audit.rs`, or under `crates/store/tests/` or `crates/pipeline/tests/` where a surface lives there);
- its rows in `docs/gates/v1/audits/purge.md`;
- `docs/decisions/*-M8-PURGE-b.md`.

`crates/api/tests/purge_audit.rs` itself only for a shared helper, named at step 0.

## Rules for findings
As in the M8-PURGE brief.
- **Security findings are held:** send them to the runner by message only. Public text gives an id, a severity and the surface, plus the held-detail sentence.
- **Ids:** new findings take `PURGE-H6` and up. Never reuse H1–H5.
- A test that would fail on main because of a held finding is not committed.
- **H1–H5 are being fixed in a held slice.** Don't re-describe them, and don't add tests that touch their surfaces' behaviour beyond what part 1 has.
- The byte scans look for marker words in the database file, the WAL and the snapshots, through the store's own files. A scan reports counts and test names only, never the bytes.

## Step 0 (no code before the runner's ruling)
- The plan: each path (file and function) on main for the four areas above, and what each test asserts. How the byte scan reaches the WAL and snapshot files, and how it keeps the WAL from checkpointing early. How expiry is driven by a test clock rather than a sleep.
- The fixture design, reusing part 1's where you can.
- The expected size; split if over about 1,500 lines.

## Process
- `.claude/skills/steward/SKILL.md`.
- Run `/security-review` on the branch before `ready-local`.
- `ready-local` before the first push, then `ready <PR> <full sha>`.
- Send messages to the runner (session_01EYhgh4JX3AmHzKXPjYCoUg) by the Claude Code Remote MCP `send_message` tool.
