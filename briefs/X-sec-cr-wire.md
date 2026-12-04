# X-sec-cr-wire part A: WIRE-02, WIRE-03 and WIRE-04 fix (blocking, wire parsers; detail held)

Runner brief, 2026-12-04. Opus, core work: untrusted-input parsers and a network client. From the 2026-11-13 code review, re-checked 2026-12-04. The runner raised WIRE-03 and WIRE-04 to blocking under `docs/security/v1/README.md` §3.

- **Branch:** `slice/X-sec-cr-wire` from current main. **PR title:** `X-sec-cr-wire: WIRE-02, WIRE-03 and WIRE-04 fix (blocking, wire parsers; detail held)`.
- **Owns (part A):** `crates/bencode/**`, `crates/metainfo/**`, `crates/tracker-scrape/**`, `fuzz/**`, `docs/decisions/*-X-sec-cr-wire.md`. Not `crates/pipeline/**` or `crates/lodestar/**`: X-filter05-fix holds the pipeline. Anything a fix needs there goes in part B, which the runner launches after X-filter05-fix merges, together with WIRE-01.
- **Spec:** `docs/security/v1/README.md` §3 and §5, `docs/architecture.md` §3 (budgets), `runner/standards.md`.
- **Findings:** the runner sends them by message. No file on any branch holds them. Public text (titles, commits, PR body, decisions file, comments) names them only by id, severity and surface.

## Step 0
Read the parsers and the scrape client, then reply to the runner with:
- the design per id;
- how each fix stays within the parser crates;
- the tests: property tests or fuzz targets for every changed parser, plus a bound test for each resource limit, without an exact-input test of a held finding (those come after the release);
- the size.
Wait for the go.

## Rules
- Exact-input tests of held findings come after the release. Use generic property tests and bounds.
- No fixed sleeps; condition waits need deadlines of at least 10 s. No CPU load tests 06:00Z–15:00Z.
- /security-review before you mark ready. Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
