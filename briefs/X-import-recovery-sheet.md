# X-import-recovery-sheet: the recovery-rate run on testerbox

Runner brief, 2026-12-19. Opus. Docs and run tooling only, no product code.

## Why
In the 1M pilot, about 86% of the owner's bitmagnet torrents came in `FILES_PARTIAL`, almost all with no file list. At 50M that's tens of millions of rows that file search can't match until the verify feeder (X-import-verify-refetch, `docs/metrics.md` "Verify feeder") fetches their info dicts. The owner wants to know the real recovery rate before deciding whether name-only search is acceptable for most of the library, or whether CR-3 / IMP-07 move earlier.

## The owner's decision (2026-12-19, recorded in the runner's next records PR)
Testerbox may run this one DHT run, through a VPN the owner sets up on testerbox, with the leak test first. Nothing else about testerbox's allowance changes: no other crawl runs there without a further owner decision.

## What to write
A run sheet, `docs/operations/imports/pilots/recovery/README.md`, plus a small collector with tests, in the style of the 1M, 10M and 50M sheets.

1. **Owner step (once).** The owner runs `infra/dev-vm/pia-login.sh` on testerbox themselves, with `--run-dir` set to the run folder the sheet names. It asks for the PIA login without echoing it and writes `secrets/wg0.conf` (root, 0600). Give the exact command and the folder. The testerbox session never sees, prints or copies the login or the key. Check that the script's run-folder rules (root-owned, root-only parents) hold for the folder you choose.
2. **The network.** Reuse the fleet's reviewed pieces instead of new ones: gluetun as in `infra/fleet/steps/vm/compose.yaml` (custom WireGuard, `VPN_INTERFACE=wg0`), and `infra/fleet/steps/vm/leak-test.sh`. Read them; don't change them. If they need a change to run on testerbox, ask the runner first.
   - The leak test runs before the start and after the end. If it fails, no run.
   - Lodestar's DHT traffic goes only through the tunnel. Keep §2.118's job-network drop rules to private ranges.
   - One crawler per public IP: testerbox's DHT traffic leaves only by its own VPN exit.
3. **The store.** Entry 2 of G-import-50M keeps `data50m` on a clean run. The run must not spoil inputs for later gates (G-rebuild-50M). **Step 0:** propose to the runner whether it runs on a copy (with the disk numbers from the 50M sheet's floors) or on `data50m` itself after a named later gate, and why.
4. **The run.** `lodestar serve` from a pinned commit of `main`, with the default config and filter packs: the crawl and the verify feeder as shipped. 24 h hard cap after a 30 min warm-up. The bench loop is paused for the run, as in the 50M sheet. A gap is a stop; never stitch runs.
5. **The collector.** Scrape `/metrics` from inside the job network every 10 min.
   - Series: `verify_feed_queued_total{via}`, `verify_feed_upgraded_total`, `verify_feed_lost_total{reason}`, `verify_feed_in_flight`, `verify_feed_cursor`, `verify_feed_max_id`, `fetch_wanted_lookups`, `fetch_wanted_lost_total`, plus the crawl's `metadata_new_verified_total` and fetch outcomes for context.
   - The count of `FILES_PARTIAL` rows and of imported rows not yet verified, read once at the start and once at the end, read-only.
   - Derived: upgrades per hour and per day, lost per hour by reason, the share of lookups that found no metadata, and the days to clear the remaining partial rows at the measured rate (and the share likely never recoverable).
   - Output: one JSON of aggregates. No hashes, names, addresses, ports or host paths.
6. **Report template.** Numbers only, per the 50M sheet's rules. The runner turns it into the owner's summary.

- **Branch:** `slice/X-import-recovery-sheet`. **PR title:** `X-import-recovery-sheet: recovery-rate run sheet for testerbox`.
- **Owns:** `docs/operations/imports/pilots/recovery/**`, `docs/decisions/2026-12-19-X-import-recovery-sheet.md`. Ask before anything else.
- **Tests:** the collector's own tests (fixture scrapes, the derived numbers, and that the output carries no hash, address or path), run in review like the other pilots' tests.
- **Step 0:** items 1 and 3 in one message before you write.
- Follow `.claude/skills/steward/SKILL.md`. Send `ready <PR> <head sha>` after ci-ok.
