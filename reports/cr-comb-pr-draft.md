Title: CR-COMB: Default on the switches and preset G-cr-qual qualified, by the defaults-only transfer

---

**Before:** a fresh Lodestar crawled with every crawler switch off but safe restart. It looked up 32 torrents at a time, and fetched metadata over TCP only. The faster settings worked only for someone who set twelve variables by hand.

**After:** the settings that passed the 36-hour run are what Lodestar ships with: the Balanced preset, 11 of the 12 crawler switches on, `route_backoff` off, and safe restart on as before. At Balanced it looks up as many as 128 torrents at a time and tries uTP before TCP. Nobody has to set anything.

**Who gets it**
- Every install, with the update. A value set in `config.toml`, by a `LODESTAR_DHT_*` variable or in the app still wins.
- No one's intensity moves.
- Remote workers keep today's settings (#1862), so their 256 MB isn't touched.

**For the owner: a refinement of §2.123 by the runner (§2.19).** Low and Aggressive get the same switches, and no run has measured either:
- **Low** still asks 50 DHT questions a second, with 32 lookups. Its uTP tries go out beside that limit: a peer that doesn't answer over uTP gets a try of up to 2 seconds before TCP.
- **Aggressive** goes from 32 lookups to 256, under the same 1,000 questions a second.
- **Memory** grows at every intensity, by about 53 to 63 MB in the DHT node once its table is full, the new 32 MiB cooldown filter included. That was measured on a worker's node with the same eight switches (#1862), not on the main process at Low or Aggressive.

## The evidence

| | |
|---|---|
| The run | TO FILL AFTER THE PASS: entry, start and end (UTC) |
| Verdict, `next` | TO FILL AFTER THE PASS |
| New searchable torrents, 24 h mean (at least 100 a minute) | TO FILL AFTER THE PASS |
| The slowest hour (at least 70 a minute) | TO FILL AFTER THE PASS |
| Discovery to searchable: half, in a backlog (within 120 s) | TO FILL AFTER THE PASS |
| Discovery to searchable: 95 %, without a backlog (within 600 s) | TO FILL AFTER THE PASS |
| Memory slope over hours 12 to 36, upper bound (at most 2.0 MiB/h) | TO FILL AFTER THE PASS |
| Q, the qualified image, and its commit | TO FILL AFTER THE PASS (commit `69618c90d`) |
| D, the image with these defaults, and its commit | TO FILL AFTER THE PASS |
| D started with no setting at all shows the qualified preset and switches | TO FILL AFTER THE PASS (`ok check_verdict`, `ok check`) |

## What changes
- **The defaults:** `impl Default for Dht` in `config.rs`, eleven values. `config.rs`'s tests now start from them.
- **`release_inactive.rs`** (its test has a new name) starts the real program with no config file and no crawler setting, and checks the preset, its source and all 13 values.
- **`lodestar settings` stops promising what isn't so.** Nothing reads `transport.utp` and `transport.fallback_to_tcp`, and no screen shows them. But the command printed `transport.utp = false` while uTP ran, and said that a change applies at the next start. Now `get`, `set` and `reset` say that the value is only saved, that nothing uses it, and that `[dht] utp` in `config.toml` or `LODESTAR_DHT_UTP` decides. Wiring the settings up is a later decision.
- **`docs/operations.md` §4.5** names uTP and says how to turn it off.
- **Texts that named the old defaults:** `docs/metrics.md`, `docs/architecture.md`, `docs/build-plan.md` (two lines, allowed here by the runner), a comment in `crates/dht` and one line in the collector's README.
- **The release candidate's dry run** (`qual.sh --check`) now stops when a crawler setting reached the program from outside. Before, that showed only after the 24-hour run.

## What else is between the qualified commit and this one
`crawl_changes.py` lists 35 files. Five are this change. Nine are tests only (#1864, #1870, #1873). Fourteen are #1865, on the query side only: it runs when someone searches, which the run never did. Seven are #1872, which changes how a store transaction takes the write lock. `docs/decisions/2026-12-29-CR-COMB.md` has the reason for each file.

**For the reviewer:** the transfer rule (plan §6.5, step 3) allows only the defaults to differ between Q and D. #1865 and #1872 are more than that. #1865 is let through by the runner's rule that query-side changes don't void the run (build plan §0.9, item 2), #1872 because the two functions it changes that can run in a crawl (`update_settings_raw` and `update_settings_text`, which save settings rows) write the same rows and take the lock at the same moment as before. The decisions file has the comparison. An earlier version of the record said that none of them runs in a crawl; the second review corrected it.

## Checks
**Passed on this branch with `main` at `78768f309`:** `release_inactive.rs` and `dht_switch.rs` (both start the real program), `cargo fmt --check`, `test_cr_qual.py` (267), `test_analyze_cr.py`, `test_collect.py` and `settings_doc.py`. The real program, started with no crawler setting, is also accepted by the candidate tools' own check that nothing was set from outside, with the qualified switches in effect.

**Passed on the branch's last commit:** `lodestar`'s unit tests (2,197), `cli_settings.rs` (with a new test for the two uTP settings), `release_inactive.rs`, `dht_switch.rs`, clippy for `lodestar` and `lodestar-dht`, `cargo fmt --check` and `settings_doc.py`. Nothing under `web/` differs from `main`.

**Not run here, left to CI:** the rest of the workspace's tests and clippy, and the web checks.

TO FILL BEFORE OPENING: anything run since, and the fresh reviewer's findings.

🤖 Generated with [Claude Code](https://claude.com/claude-code)
