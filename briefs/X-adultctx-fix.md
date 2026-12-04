# X-adultctx-fix: ADULTCTX-01 fix (blocking, child-safety core; detail held)

Runner brief, 2026-12-04. Opus, core work: the child-safety core. Found during X-filter05-fix; the runner rated it blocking under `docs/security/v1/README.md` §3.

- **Branch:** `slice/X-adultctx-fix` from current main (X-filter05-fix is merged). **PR title:** `X-adultctx-fix: ADULTCTX-01 fix (blocking, child-safety core; detail held)`.
- **Owns:** `crates/filter/**`, `crates/store/src/**`, `crates/pipeline/src/**`, `crates/pipeline/tests/**`, `docs/decisions/*-X-adultctx-fix.md`. If the fix belongs in another crate, name it at step 0 with the smallest change; the runner decides.
- **Spec:** `docs/architecture.md` §20 (the child-safety core, §20.5 and §20.8 budgets, §20.9), `docs/security/v1/README.md` §3 and §5, `runner/standards.md`.
- **Finding:** the runner sends it by message. No file on any branch holds it. Public text names it only by id, severity and surface.

## Step 0
Reply to the runner with:
- the design and where it lives;
- the precision impact on the shipped corpus;
- the budget impact (§20.8);
- whether `CORE_VERSION` moves and how stored torrents are judged again;
- the tests: generic properties only, no exact-input test of the held finding (those come after the release);
- the size.
Wait for the go.

## Rules
- Exact-input tests of held findings come after the release.
- No fixed sleeps; condition waits need deadlines of at least 10 s. No CPU load tests 06:00Z–15:00Z.
- /security-review before you mark ready. Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
