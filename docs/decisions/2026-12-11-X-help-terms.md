# X-help-terms decisions

X-help (`docs/decisions/2026-11-28-X-help.md`) shipped eight "What's this?" popovers in the help topics. This slice decides which other terms the topics use earn one, given the popover's lazy cost (architecture §10.14.1, `docs/ui-glossary.md`), and adds them in en and zh.

## Step 0: which terms earn a popover
A term earns a popover when a topic's item uses a glossary term (`docs/ui-glossary.md`) that the item doesn't explain itself, for the reader of `docs/owner-decisions.md` §2.14.
- **Already have one (8):** estimate and junk (Search), seeders (Torrent), discovered and backfill (Discover), alert (Alerts), version group and clone (Compare).
- **Earn one (2):**
  - **`update_fix`**, Settings item 3 ("Fixes only is the safe choice"): the item names the level but not what it holds, and the choice is a safety one.
  - **`torznab_key`**, Connect item 1 ("Make one key per app"): the item doesn't say what the key is for or which scope to give it.
- **Don't earn one:**
  - **Defined in place:** `setting_env` (Settings item 2 says what the lock means), `needs_attention` on Settings item 1 (the item is the glossary's definition), `warming_up` (Discover item 2 already carries backfill's popover).
  - **No glossary entry:** setup token, feed token, info hash, Crawl intensity, companion, status pill. A popover's text comes from the glossary (the brief), so these need a glossary entry first.
  - **Wording drift, not a missing popover:** "Needs attention" on Insights item 2 and "Something's wrong" item 3 names the status pill, where the glossary's `needs_attention` is the Overview's list. That is X-glossary-drift's to settle (`runner/slices.yaml`), not a popover here.
- **Lazy cost:** the popover's chunk carries `terms.ts`, so every term in it costs every topic that opens a popover, whether or not that topic shows the term. So this slice also moves the nine terms no topic uses (unverified, trackers reporting, composition, DHT estimate, KiB/MiB/GiB, never scraped, hidden by filters, searchable, resolved title) into `index-terms.ts`, which only `/help` imports. `/help` still lists all nineteen terms: the popover terms first (each popover's "More in Help" lands on its `#term-<key>` entry), then the others. A term a topic starts to use moves to `terms.ts`: svelte-check refuses a topic's term that isn't there (`TermKey`), and `help.test.ts` ("keeps in the popover module only the terms a topic uses") fails on a term there that no topic uses.

## Texts (builder's call as acting runner)
- **Fixes only:** "Updates that hold bug and security fixes only. They never migrate your data, rebuild the search index or change the config." Checked against architecture §12.2's Fix level (no schema migration, no reindex, no config change). The label is the one Settings → Updates and the topic show ("Fixes only"), not the glossary's bare "Fix"; zh 仅修复, the Settings label.
- **Torznab key:** "An API key that lets one app, such as Sonarr, search your index. Give it the Torznab scope only. Its secret is shown once; Lodestar keeps only a hash." Checked against the code: the scope is `torznab`, shown as "Torznab" under "What it can reach" in the key form, so the text capitalises it as the form does; the secret is returned once (`CreatedKey`, `crates/api/src/dto/keys.rs`) and only its SHA-256 is kept (`crates/api/src/keys.rs`). zh Torznab 密钥, the glossary's proposal.
- Existing texts are unchanged.

## Size (runner §2.26; flagged to the owner under §2.19)
Measured with `npm run size:ci`, gzipped, `origin/main` 1bc840531 → this branch:

| Entry | Before | After | Limit |
|---|---|---|---|
| Help route (own JS + CSS) | 12,892 | 13,256 | 12.92 → 13.26 KB |
| Help topic route (own JS + CSS) | 12,092 | 12,110 | 12.11 KB (unchanged) |
| Help term popover (on demand) | 36,048 | 34,922 | 36.05 KB (unchanged) |

- **The runner raised one limit:** "Help route" in `web/.size-limit.mjs` (outside this slice's owns, named by the runner), to the measurement rounded up to the entry's 0.01 KB step. No other limit rose. The route is lazy, outside the Search budget (§10.1); it now carries the nine index-only terms that the popover chunk used to.
- The popover stays lazy (it loads after a topic is shown) and is 1,126 B smaller. The topic route is at its limit.
