# Builder review of #1385 (head 80173b86), 2026-12-09T15:05Z

Verdict FIX: no blocking, five important text or owns fixes (standards §5, same PR). status-connector `npm test` passed on 80173b86.

## Important
1. The handover changes §2.102 (who merges, slots, runner-state). Add an owner-decisions entry citing the owner's message (2026-12-08T17:00:39Z), and correct the records file's line 3 "No owner decision changes".
2. X-regex-percolate-scope: #1382 already narrows later percolation runs by the range via `seal_where`. The open gap is narrower: a run's first search and a promoted row's first due take the unsealed path (narrowed by the query's clauses, not the range). Fixing it shifts the seal counts that the `cancel_at_seal` and `stop_at_seal` hooks rely on, which on #1382's head live in `crates/api/src/search_live.rs`. Reword the title and notes, and add those hook test files to owns.
3. X-alert-noun-rest owns misses `crates/lodestar/src/settings/golden/settings_index.txt`, `crates/api/tests/golden/saved_not_found.txt`, `alerts_list_unknown.txt`, `web/src/lib/api/openapi.json` and `schema.d.ts`. #1381's leftover list also names `crates/store/src/api_keys.rs`, `crates/integrations/src/notify/mod.rs` comments and three user docs; `docs/query-language.md` will contradict the `search.percolate_regex_stopped` text once #1381 merges. Add them or give the docs their own slice.
4. X-pia-region-id-check notes: a malformed id doesn't drop every region; a malformed region shape does (`.servers.wg: true` makes jq exit 5). The slice is already built as #1386 and covers both (id rule, per-region `?`, duplicate ids never offered, plain string compare for argv and the kept region instead of `grep -qx`). Update the notes to match.
5. X-capacity-source-by-pool-reason owns misses `crates/pipeline/src/dht.rs`, `crates/lodestar/src/worker/dht.rs` and `crates/dht/src/node/mod.rs` (CapacitySource and the request commands).

## Polish
- `dht_sample_known` and `dht_sample_struck` are plain gauges (collect.py PLAIN, not LABELLED); only `dht_sample_streak_events_total{event}` is labelled.
- "One PR" for both collect-allowlist slices leaves one never shown done on the dashboard.
- X-bt-count-heal: "triggers" reads like SQL triggers (the recount rules are meant); "no migration" is firmer than #1373, which allows one through the migration queue if needed.
- X-rowactions-cards-arrowdown: say no size raise.
- X-shell-nav-cls will show done on the dashboard (#1378 and #1384 both carry its id); a fresh id such as X-shell-nav-cls-b may be better.
- The X-alert-noun-rest and X-regex-percolate-scope notes cite #1381 and #1382 decisions files not yet on main.
