# M8-PURGE: the purge and isolation audit
**Model:** Opus. **Branch:** `slice/M8-PURGE`. **PR title:** `M8-PURGE: <title>`.

## What
A 1.0 gate audit, with tests, of every way Lodestar deletes or isolates data:
- every source kind's purge (DHT, feeds, importers, Account and External sources, workers per WK-12/WK-13), including claims, rollups and enrichment;
- snapshot and migration-snapshot purge and expiry;
- `secure_delete` and the WAL scrub;
- what Torznab, Stremio, feeds and export can still reach after a purge.

The output is an executable audit, `crates/api/tests/purge_audit.rs`, plus a findings document, `docs/gates/v1/audits/purge.md`, in the format of the other files in `docs/gates/v1/audits/`.

## Spec
- `runner/slices.yaml` entry `M8-PURGE`, and `runner/standards.md`.
- Architecture §18.1 and §18.9.
- `docs/owner-decisions.md` §2.16, §2.17 and §2.21: the purge and expiry rules and the 30/90-day limits.
- WK-12 and WK-13's decisions files (purge by worker).

## Owns
- `crates/api/tests/purge_audit.rs`;
- `docs/gates/v1/audits/purge.md`;
- `docs/decisions/*-M8-PURGE.md`.
- The audit finds, it doesn't fix. A defect becomes a finding with a proposed X-slice, sent to the runner.

## Rules for findings
- **Security findings are held.** A finding that lets purged or isolated data be reached again is security-relevant.
  - Send it to the runner by message only, with the full detail.
  - Public text (the audit doc, tests, PR body, commit messages) gives only an id, a severity and the surface, plus "Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)."
  - Test names stay neutral.
  - A test that would fail on main because of a held finding is not committed. Describe it to the runner.
- Every number or claim in the audit doc cites the test or command that shows it.

## Step 0 (no code before the runner's ruling)
- The audit plan: the list of purge paths and surfaces found on main (file and function), and what each test asserts.
- The fixture design.
- The expected size; split if over about 1,500 lines.

## Process
- `.claude/skills/steward/SKILL.md`.
- Run `/security-review` on the branch before `ready-local`.
- `ready-local` before the first push, then `ready <PR> <full sha>`.
