# X-unraid-worker-detect (builder brief, 2026-12-12)

**Slice:** X-unraid-worker-detect, follow-up from #1416 review (X-unraid-no-empty-dht-interface). Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-unraid-worker-detect` from current `main`.
**PR title (exact):** `X-unraid-worker-detect: The Unraid validator finds the worker command after options`
**Owns:** `packaging/unraid/validate.py`, `packaging/unraid/test_validate.py`, `docs/decisions/2026-12-12-X-unraid-worker-detect.md`, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem (from #1416's review)
1. `validate.py` decides whether a template is a worker from PostArgs' first word, so a template whose PostArgs is `--config PATH worker` is treated as a main template and refused for declaring `LODESTAR_DHT_INTERFACE`.
2. When only the Default is blank (Value set), the message says "empty value", which is misleading.

## Do
1. Step 0: read #1416's decisions file and how `lodestar`'s CLI parses its arguments (which global options take a value, e.g. `--config PATH`). Detect the subcommand as the first non-option word, skipping each option's value where the option takes one; base the skip list on the real CLI, not a guess, and say where you read it.
2. Fix the message wording so it says what is actually blank (Default, Value, or both).
3. Tests in test_validate.py for: `worker`, `--config /x worker`, `--config=/x worker`, `serve`, empty PostArgs, and an unknown option (fail safe: treat as main template, so the stricter rule applies; say so).
4. Run `python3 -I packaging/unraid/validate.py` on the repo's templates and `python3 -I -m pytest packaging/unraid/test_validate.py` (or unittest, as the file uses).
