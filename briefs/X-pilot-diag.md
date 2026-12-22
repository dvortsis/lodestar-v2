# X-pilot-diag: Pilot drivers keep going past a prelude HTTP error and sample CPU and progress during the drain

**Model:** Sonnet (test drivers, Python). **Kind:** helper.

## Why
Two gaps the import pilots hit:
- **The prelude stops the run.** In `docs/operations/imports/pilots/10m/diag10m.py`, `restart()` runs a prelude after each restart: login, then the mix's first 50 queries via `ls.search(q)`. One HTTP error there (such as a 503 from a cold first search) ends the whole run, and the error's code isn't recorded. An earlier 50M run lost hours the same way.
- **The drain samples only memory.** In `docs/operations/imports/pilots/50m/pilot50m.py`, the drain is sampled for RSS only (around line 685). When entry 3's drain ran slower, there was no CPU or progress series to diagnose it from. `rebuild10m.py` already has a `drain_progress` to reuse.

## Do
1. **The diag10m prelude:**
   - Record each HTTP error: status, the server's error code if present (an `error=` value or a JSON `error` field, as an identifier only, never a query or a name), and the query's index in the mix, not its text.
   - Carry on with the next query.
   - The prelude fails the phase only if more than 10 % of its queries error, and the phase's result then says so.
   - Report counts by code in the phase result.
2. **The pilot50m drain:** every sample interval, record:
   - the server process tree's CPU seconds (`/proc`, as diag10m's `pid_stat` does);
   - the drain's progress (searchable rows against stored rows, or whatever `drain_progress` reads), with the time.

   Write them to the run's results (one line each, JSON lines), so a slowdown shows as falling work per CPU-second. Keep a sample cheap: no full-table counts.
3. Tests in the existing `test_*.py` files: a fake server that 503s on prelude query 3 doesn't stop the run, and its code is counted; more than 10 % errors fail the phase; the drain sampler records CPU and progress from a fake `/proc`.
4. Update the two READMEs' result fields.

## Owns
`docs/operations/imports/pilots/10m/diag10m.py`, `test_diag10m.py`, `docs/operations/imports/pilots/50m/pilot50m.py` and its tests, the two READMEs, and this slice's placement entry in `runner/slices.yaml`.

## Done when
- `python3 -m unittest` passes in both pilot folders.
- CI is green.
- Nothing on testerbox changes: the drivers there are copies, and entry 3 keeps its own.
