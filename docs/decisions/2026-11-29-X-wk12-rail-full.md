# X-wk12-rail-full decisions (PR pending)

Finishes the rail that `2026-11-28-WK-12.md` ("Rail: partial until X-wk12-rail-full") left partial. After this, no path writes a `REMOTE_UNVERIFIED` row without the remote worker that wrote it. Purge-by-worker reaches every such row, and one pass of `Store::purge_unattributed_remote_step` stays complete (architecture §18.5, §19.7; WK-9's privacy gates). It supersedes that file's "Not yet refused" list. The runner approved the plan at step 0 (2026-11-29T00:28Z).

## The full refusal
- **Each check runs before the write transaction opens (`Error::Invalid`), and refuses the whole batch:** its import rows, its local rows and its touches.
  - **`Store::write`:** a prepared row carrying the bit, from the dict or the commit, whose `prepared_by` entry is 0 **or missing**. An empty `prepared_by` no longer skips the check (`workers::check_attributed`).
  - **Import rows** (`WriteBatch::torrents`, `Store::insert`): refused outright when they carry the bit (`workers::check_import`).
    - An import names no worker, so its row could never be attributed.
    - A remote worker's record goes through `WriteBatch::prepared` with its worker.
  - **`Store::promote`** delegates to `promote_from(…, 0)`, so a remote record is refused there too. `promote_unchecked` folds into `promote_from`, so no path bypasses the check.
- **No production behaviour changes.**
  - **`promote_from`'s only production caller** is the writer (`crates/pipeline/src/writer.rs`), which passes the authenticated session's worker. It's 0 only for the built-in worker, whose records never carry the bit.
  - **`Store::promote`** has no production callers. Its callers are tests (the `lodestar` crate's `percolator.rs` test module among them), and none promotes a remote record.
  - **The bit's only producer** is `pipeline/src/remote.rs`. It reaches the store through the writer's `prepared` and `prepared_by`, which WK-12 already checked.
  - **Owner imports and local DHT finds** never carry the bit, so they write and promote as before. `the_rail_covers_every_write_path` checks both.
- **Usenet and a remote record:** `promote_from` refuses a remote record before it looks for a usenet item, so a remote usenet record gets `Invalid`, not `NeverVerified`. That was already so under WK-12. Nothing produces such a record.

## Tests that wrote remote rows without a worker
- **The true list.** The full refusal was run over the whole workspace, the `lodestar` crate included (2026-11-29). It found 27 tests in 22 targets:
  - api: `src/alerts.rs`, `tests/{export_bitmagnet,provenance,torznab}.rs`;
  - pipeline: `tests/{adult_enrich,health,identify,refetch_private,torrent_cache}.rs`;
  - search: `tests/import_verified.rs`;
  - the ten plugin tests in `sources-plugins/tests`;
  - store: `tests/{partial_privacy,swarm}.rs`.

  The `lodestar` crate, `api/tests/{send,alerts}.rs` and `api/src/torrents.rs` already passed: they set the bit with SQL or test pure rows.
- **A gate test writes an ordinary row, then sets the bit with SQL.** It uses one test-only helper per crate, `mark_remote_unverified(store, id)`, which asserts that exactly one row changed:
  - `crates/{api,pipeline,store}/tests/support/remote.rs`, `#[path]`-included. `api/src/alerts.rs` includes it in a `#[cfg(test)]` module.
  - `sources-plugins/tests/support/harness.rs`, which all ten plugin tests already include.
  - The row then holds what a v0.5.2 store or a remote record holds. Every privacy-gate assertion is unchanged.
- **The search test** writes its remote rows through the writer path, with `prepared_by: &[1]`. It is a real attributed remote row, and the test's `verified` expectations are unchanged.
- **The legacy-row SQL in `store/tests/workers.rs`** moves to the shared helper.

## Rail tests
- **`the_rail_covers_every_write_path`** (`crates/store/tests/workers.rs`) checks each newly refused path, with nothing written:
  - a batch that names no workers, carrying the commit's bit or the dict's;
  - an import row carrying the bit, both alone and beside attributed prepared rows;
  - `Store::insert`;
  - `Store::promote` with either bit, leaving the item in place.

  It then checks that an ordinary import, a local row, a local promotion and an attributed remote row still go through, and that only the remote row is attributed.
- **Checked against the old rail:** with `main`'s partial rail, the test fails.
