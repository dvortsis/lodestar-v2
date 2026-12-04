# X-sec-cr-dht: DHT-05, DHT-09, DHT-10 and S4-09 fix (important, network; detail held)

Runner brief, 2026-12-04. Opus, core work: the DHT node and untrusted network input. DHT-05, DHT-09 and DHT-10 come from the 2026-11-13 code review; S4-09 comes from M8-SEC-4. M8-SEC-1 takes all four as known.

- **Branch:** `slice/X-sec-cr-dht` from current main. **PR title:** `X-sec-cr-dht: DHT-05, DHT-09, DHT-10 and S4-09 fix (important, network; detail held)`.
- **Owns:** `crates/dht/**`, `crates/crawler-sim/**`, `docs/decisions/*-X-sec-cr-dht.md`. If a fix needs anything outside these, say so at step 0 and don't edit it.
- **Spec:** `docs/security/v1/README.md` §3 and §5, `docs/architecture.md` §5 (DHT) and §3 (budgets), `runner/standards.md`.
- **Findings:** the runner sends them by message. No file on any branch holds them. Public text (titles, commits, PR body, decisions file, comments) names them only by id, severity and surface.
- **Crawler rate:** the crawler gate (100 a minute) and round 1 must not lose throughput. Any new limit needs a crawler-sim run before and after, with the numbers in the PR body. Run it outside 06:00Z–15:00Z, or keep it short and light.

## Step 0
Read the node actor, the routing table, lookups and the secure-id module, then reply to the runner with:
- the design per id;
- the crawl-rate risk of each change and how crawler-sim will show it;
- the tests: a bound test for each limit, plus property tests where they fit, without an exact-input test of a held finding (those come after the release);
- the size.
Wait for the go.

## Rules
- Exact-input tests of held findings come after the release. Use generic property tests and bounds.
- No fixed sleeps; condition waits need deadlines of at least 10 s. No CPU load tests 06:00Z–15:00Z.
- /security-review before you mark ready. Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
