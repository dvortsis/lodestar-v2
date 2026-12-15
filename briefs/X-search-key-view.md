# X-search-key-view: Search API keys see what the key's scope allows, from the index itself

Runner brief, 2026-12-15. Opus, core (search index, query compile, API key visibility).

- **Branch:** `slice/X-search-key-view`, from current main.
- **PR title:** `X-search-key-view: Search API keys see what the key's scope allows, from the index itself`.
- **Owns:** `crates/search/**`, `crates/api/src/search.rs`, `docs/decisions/*-X-search-key-view.md`. Step 0 names any other file (API tests, `openapi.json` / `schema.d.ts` regenerated, never hand-edited); ask before touching it.
- **One at a time with any slice that owns `crates/search`.**

## Background
`docs/decisions/2026-12-14-X-apisec01-fix.md` (#1485) opened the read-only search routes to keys with the `search` scope and failed closed in three places, because the index couldn't tell the difference itself:
- a key's view is `verified:yes` only, so imported rows are left out (flag e);
- `sig:` by info hash is refused for a key (`400 key_sig_reference`, flag d), because `compile.rs` `visibility_clause` resolves the reference under the session's visibility clauses only;
- each served row is checked again on the stored row (`withheld_from_key`).

## Work
1. **An index term for a remote worker's find the coordinator never hashed** (`flags::REMOTE_UNVERIFIED`), so the index tells it apart from an import. Follow the population contract (`docs/decisions/2026-11-04-SB-6.md`, `population.rs`): a new generation, the walk, and what a key sees while the walk runs (fail closed).
2. **A key's view takes imports back:** `verified:yes,imported` without remote-unverified rows, as Torznab's view intends, with counts, facets and totals exact under it.
3. **`visibility_clause` takes the key's clauses,** so `sig:` by info hash resolves within the key's view, and the `key_sig_reference` refusal goes.
4. **Further paths:** the runner sends, by message, a short list of other paths to check against a key's view. Keep their specifics out of public text (PR, decisions file, comments, test names) unless the runner says otherwise.
5. `withheld_from_key` stays as a second guard.
6. **Tests:** a key never counts or sees a remote-unverified row, through hits, totals, facets, `hash:`, prefixes and `sig:`; imports return for a key; `sig:` by hash for a key finds only public rows; the population walk fails closed; and each path from item 4 is pinned. Mutate each guard and show a test fails.

## Step 0
Send the runner (by message): where each piece lives, the index term and population plan, the files, an estimate of changed lines, and the tests. Wait for the runner's go.

## Rules
- Run the full pre-push list in CLAUDE.md, and the web checks if the API schema changes.
- Run /security-review on the diff, and a fresh Opus self-review before the PR. No fixed sleeps.
- Follow `.claude/skills/steward/SKILL.md` and `runner/standards.md`. The runner merges.
