# X-pair-keys decisions

A keyed storage format for the store's hybrid-swarm pair records (`crates/store/src/pairs.rs`, schema V26), with the runner's rulings of 2026-12-19Z. A hold under either hash of a pair reaches the other on every write path, delete and release, as `docs/decisions/2026-11-29-X-filter03-fix-c.md` set out.

- **The format (V26, `swarm_pair_keys`).** Each pair `(v1, v2)` is two rows, one per hash `h` with partner `p`:
  - `k = HMAC-SHA256(key, "k" ‖ h)[..20]`;
  - `sealed = p ⊕ HMAC-SHA256(key, "s" ‖ h)[..20]`.

  A lookup computes `k` from the hash it has and opens each row's partner with that hash's pad, so every caller gets the hash's partners. HMAC is the workspace's `hmac` crate over `sha2`, pinned to the RFC 4231 test vectors (`pair_key::tests::the_mac_is_hmac_sha256`).
- **The key** comes from the install's `seal.key`, derived with its own label (`PairKey::from_seal_key`), so it is no other use's key. It lives outside the database and is in `lodestar backup` and the docs. No secret or derived key appears in logs, errors or `Debug` (`PairKey(***)`). Errors name `seal.key` only.
- **SQL functions on every connection.** `pair_k(h)`, `pair_open(h, sealed)` and `pair_check()` are registered by `open::harden`, which every store connection goes through: the writer, readers, offline and immutable opens, snapshot and restore copies, a migration's and a schema check's own connections. `every_store_connection_has_the_pair_functions` checks each opener. They're deterministic and innocuous, which the triggers' `trusted_schema = OFF` requires. The rusqlite `functions` feature was approved at step 0. The three triggers that clear a held hash's partner's unverified items and import candidates look the partner up the same way.
- **Which key a connection uses:**
  1. its store's own (`StoreConfig::pair_key`, tests);
  2. else the key installed for the data folder that holds the file (`pair_key::install(data_dir, key)`; nested folders take the deepest; a different key for the same folder is refused, never swapped in);
  3. else, for an in-memory database, a fixed public **development key**, quietly. An in-memory database keeps nothing, so the binary's development-key refusal doesn't apply to it (`lodestar settings` checks values on one);
  4. else, for a file, the development key with one warning a process, or, once the binary has called `require_install`, no key: the connection's pair functions refuse every call, and a writable open is refused ahead of any migration or write.
- **The development key** is for library callers and tests that install nothing. No build of the binary writes under it:
  - `main` calls `pair_key::require_install()` first;
  - from then on a writable open of a file under no installed folder, or of a store whose records the development key wrote, is refused and points to the recovery step;
  - the warning names no key material.

  `tests/pair_key.rs` (store) and `tests/pair_records.rs` (the real binary) check this.
- **Every restore path loads the key ahead of opening a snapshot writable:** `lodestar rollback` (its config load), the Unix update rollback and the Windows portable one (`serve`), and the MSI's scrub (the service's config load). The Unix journal reports a missing key by name: the folder's `seal.key` isn't loaded (`pair_key::key_installed_for`, tested in `tests/pair_key.rs`).
- **Where the binary installs the key:** `Config::install_pair_key`, in `config.rs`, reads `seal.key` or creates it, so the CLI and the server agree.
  - **Called from:** the CLI's config load (`cli::load_config_on`, after the folder check), which covers every verb that opens a store and `worker`; plain `serve`, after the privilege drop and the data-folder check, ahead of the Unix supervisor, and on Windows once `windows::data_folder::secure` has made the folder private, so an update rollback can open the snapshot it restores; `serve`'s start, once it has made the data folder; and the MSI's scrub, which reads the key once the service's folder checks have passed and never makes it.
  - **Verbs that open no store** (`healthcheck`, `lists`) neither read nor install the key.
  - **A data folder holding only `seal.key`** is plainly Lodestar's: `seal.key` is one of the Unix folder markers (`data_dir::MARKERS`, `WORKER_MARKERS`), as on Windows, so an open folder holding only the key is made owner-only (`a_folder_holding_only_the_seal_key_is_tightened`).
  - **The fixture** (`serve --fixture`) installs a fresh key for its folder, builds into the empty folder, then writes the key as the folder's `seal.key` (`config::write_seal_key`). On Windows that key, like every `seal.key`, takes its folder's protection.
  - **Verbs that only read the store** (`stats`, `backup`) read `seal.key` if it's there and never create it, so neither they nor a healthcheck run ahead of the server's first start leave a key file with the wrong owner (`config::tests::a_verb_that_only_reads_never_makes_the_seal_key`). A malformed `seal.key` fails them, naming the file. `backup` warns when the store holds pair records and the folder has no `seal.key`: the restored copy couldn't be written to without it (`a_backup_of_pair_records_without_the_key_warns`).
  - **Tests:** `config::tests::every_entry_installs_the_pair_key_before_a_store_opens` and `services`' `a_taken_http_port_fails_the_start_before_anything_runs`.
- **The key check.** `settings` row `pairs.key_check` holds 8 bytes of an HMAC under the key, which say nothing about it.
  - **When it's written:** with the first pair record, or by V26's conversion. A store with no records takes whichever key writes one first.
  - **On a mismatch,** or records with no check (held as another key's, fail-closed): a writable open is refused, and a read-only connection's pair functions fail every call.
  - **Opens with no schema check** (`open_to_replace`, `open_beside`, and the inert open of a newer schema's file through `open_file` or `open_immutable`) get the read-only check too, so a query under another key fails and never reads the pairs as empty (`every_unchecked_open_holds_to_the_key`).
  - **A rollback's V26 copy** takes the live store's check with the live records.
- **Recovery:** `lodestar reset-pair-records` (offline; asks first, `--yes`) is for a store whose `seal.key` was lost or replaced.
  - It holds the store exclusively, as `rollback`, `vacuum` and `reindex` do. It and `rollback`'s restore are the only callers of the replacing opens (`cli::rollback::tests::only_restore_opens_a_store_to_replace_it`); the parallel re-judge's write guard lists its delete, which runs only offline.
  - It drops the records and records the folder's current key, so the store opens. It does the same for each snapshot beside the store that the key can't read, keeping the snapshot's modification time, so the hourly snapshot pass opens them too.
  - It runs only when the folder's `seal.key` is the key installed for the store's folder (`a_reset_under_another_installed_key_changes_nothing`). The registry names a folder by its canonical path, or as given when that can't be resolved, the same way on install and lookup.
  - It uses the replacing open only for the key check's refusals; any other refusal stands. When the store and its snapshots open with the folder's key, it changes nothing and says so.
  - After the reset, a hold under one hash of a hybrid covers the other once that torrent's info dict is fetched.
  - Losing `seal.key` costs the sealed names and the pair records.
- **The migration (V26)** is pure SQL on a connection with the functions. It converts every `swarm_pairs` row, writes the check when it converted any, drops `swarm_pairs` and its index, and checkpoints (`TRUNCATE`; a busy checkpoint is tried once more, then reported on stderr, and a later checkpoint completes it). `the_migration_converts_to_the_keyed_format` and `pair_records_are_stored_keyed` check the stored format. In the binary, a migration with no key for its folder is refused ahead of its first statement.
- **Every reader of the pairs uses the keyed table** (runner grants): the snapshot purge's partner expansion (a keyed branch for V26 snapshots beside the `swarm_pairs` one for V19–V25), `Plan::KNOWN_THROUGH` 26, the rollback's ordering for a copy that knows the pairs, `Store::held_partners`, and `hide_under_lists`.
- **Rollback copies (`pairs::carry_to_copy`):**
  - **A V26 copy** takes the live store's records and check as they are.
  - **A V19–V25 copy** gets a `swarm_pairs` row, from the live records, for each hash it holds or one of its lists names. That is enough for its build to keep each hold, and each list's put-aside, reaching the partner (`a_rollback_copy_follows_a_list_through_the_pairs` covers V24 and V25).
  - **A copy at an older schema** gets, for each hash it holds, a copy of the hold for a partner not held there and the deletion of what's stored under either hash.
  - **After a restore to an older schema,** a pair whose hashes the copy neither holds, lists nor stores isn't kept, so a later hold under one of them doesn't reach the other. Each restore path restores the copy for the schema it holds (`lodestar rollback` and the update rollbacks), and the copy isn't migrated at restore. `a_plain_copy_takes_only_the_pairs_it_holds_lists_or_stores` pins this.
  - An older build refuses a V26 store outright (its schema version is too new).
- **Raw-open audit.**
  - **In the store:** every production connection comes from `open.rs` (`Store::open` and `open_in_memory` through `init`, `open_reader`, `open_file`, `open_immutable`, `open_beside`, `open_to_replace`). The two `schema_check` in-memory builds run migrations, which register the functions themselves.
  - **Elsewhere in the workspace's non-test code:** `lodestar/src/fixture.rs` reads the fixture marker immutable, and `sources-importers/src/magnetico.rs` reads a Magnetico database. Neither writes a hold table. `cli/rollback.rs`'s and `update/restore_scrub.rs`'s raw opens are test-only; its production path is `open_file`.
  - **Every writable store open in the binary is under its data folder:** the database, the rollback's staged copy beside it, and the update rollbacks' `restore_scrub` on the snapshots beside it. `backup --to` copies with `VACUUM INTO` from a read-only connection and never opens the copy. The Windows rollback check's `open_immutable` of a snapshot is read-only. Under the development-key refusal, a writable open outside a keyed folder is refused.
- **Cost on the hold-check path:** one probe of the keyed primary key. Measured with `pair_lookup_cost` (ignored; release build; 100,000 pairs; 200,000 lookups, half of them paired; each reader on its own connection, as X-rejudge-parallel measured): 3.08 µs a lookup with 1 reader, 0.83 µs with 4, inside the 10% budget.
