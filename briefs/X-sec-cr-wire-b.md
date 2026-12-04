# X-sec-cr-wire part B: WIRE-01 fix and the wire parsers' wiring (important, wire parsers; detail held)

Runner brief, 2026-12-04. Opus, core work: the metadata pipeline, settings and a network client. Part B of X-sec-cr-wire; part A (#1277) changed the parser crates and the scrape client only. WIRE-01 is not held; the rest of part B's detail is, and the runner sends it by message.

- **Branch:** `slice/X-sec-cr-wire-b` from current main, after #1277 and X-adultctx-fix (#1281) merge (X-adultctx-fix owns `crates/pipeline/src/**` until then). **PR title:** `X-sec-cr-wire-b: WIRE-01 fix and the wire parsers' wiring (important, wire parsers; detail held)`.
- **Owns:** `crates/pipeline/src/**`, `crates/lodestar/src/**` (not `crates/lodestar/src/update/**` or `cli/rollback.rs`, which X-crfix-update holds, nor `companions.rs`, `companion_wiring.rs` or `cli/companion.rs`, which X-crfix-companions holds), `crates/tracker-scrape/**`, `docs/decisions/*-X-sec-cr-wire-b.md`. Anything outside goes to the runner first.
- **Spec:** part A's decisions file (`docs/decisions/2026-12-04-X-sec-cr-wire.md`), `docs/architecture.md` §3 (budgets) and line 138 ("anything larger is recorded as oversize"), `docs/security/v1/README.md` §3 and §5, `runner/standards.md`.

## Scope
1. **WIRE-01 (not held).** `fetch.max_metadata_mib` accepts 1–64, but the prepare stage parses with `Limits::DEFAULT` (`max_info_bytes` 16 MiB), so a hash-verified info dict over 16 MiB is counted as invalid, not oversize. Build the parse `Limits` from the same settings the fetcher uses, and report a torrent refused as too large (by bytes, or by part A's decode budget) as oversize, not invalid.
2. **Part A's budget, wired in.** Part A gives `Limits::parse_reserve()` for a caller to reserve before parsing, and decodes refuse past their budget. Part B makes the pipeline use them. The runner sends the specifics by message.
3. **LAN trackers named by host name.** Part A stopped scraping them (its decisions file). Bring them back without loosening part A's redirect rule.
4. **Pipeline health.** A refused non-public scrape target currently logs as "other". Give it its own reason.

## Step 0
Read the pipeline's prepare stage, the fetch and parse settings, the cluster's worker path and the scrape client, then reply to the runner with:
- the design per item, including how a reserve that can't be met is handled on a worker and on the main node;
- what changes in settings and pipeline health, and any user-visible text;
- the tests: property or bound tests for each limit, a test that each new mapping fails without its change, and no exact-input test of a held finding (those come after the release);
- the size.
Wait for the go.

## Rules
- Public text (titles, commits, PR body, decisions file, comments) names held findings only by id, severity and surface.
- No fixed sleeps; condition waits need deadlines of at least 10 s. No CPU load tests 06:00Z–15:00Z.
- /security-review and a fresh second read before you mark ready. Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
