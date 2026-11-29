# X-healthz-store-writes (runner brief, 2026-11-29; for a Duet-owned slot)

- **Slice:** X-healthz-store-writes. Opus, core (health reporting; the update probation reads it).
- **Branch:** `slice/X-healthz-store-writes` from current `main`.
- **PR title (exact):** `X-healthz-store-writes: Health reports store writes that keep failing`
- **Drive the PR with** `.claude/skills/steward/SKILL.md`. **Ready signal:** `ready <full sha>`. Only the runner merges.

## What X-test-vm found
- On a full disk, store writes fail about every 10 s (`pipeline.store_write_failed`), but `/healthz` returns 200 on every check (12 of 12 over 120 s). Docker's and Unraid's health checks don't notice.
- `/healthz` is `crates/lodestar/src/http.rs`, `fn healthz`. It also logged `search.suggest_titles_failed` on the full disk.

## Careful: who reads /healthz
- The Docker HEALTHCHECK and the Unraid template.
- **The update probation** (`crates/lodestar/src/update/probation.rs`, and `windows/portable.rs`) uses `/healthz` to decide whether a new version is healthy. An unhealthy answer there rolls an update back, so a full disk must not look like a bad update.

## Step 0: propose a design before building
- **The runner's default:** `/healthz` returns 503 with a short reason (`store_writes_failing`) once writes have failed continuously for a set time (for example 60 s), and recovers by itself. The update probation keeps its own check and ignores this reason, or reads a separate liveness answer.
- Say which code paths read `/healthz` and how each is handled. Cover the docs too: `docs/operations.md` and the user guide's health section, if present.

## Rules
- **Owns:** `crates/lodestar/src/http.rs` (the health handler), the write-failure signal it reads, its tests, and `docs/decisions/*-X-healthz-store-writes.md`. The probation files only after the runner's ruling at step 0.
- **Waits for #1224 to merge,** which owns `crates/lodestar/src/update/**`.
- Tests use condition waits with deadlines of at least 10 s; no fixed sleeps.
