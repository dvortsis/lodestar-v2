# X-lease-epoch-durable decisions

## What the code does
- **The lease epoch is on disk before the first lease goes out (§19.3).** Each start of the coordinator takes a later lease epoch than the last, and saves it as the setting `lease_epoch_floor`. That write is now synced to the disk (`synchronous=FULL`), so it holds through a power loss. If it fails, the start fails, as before.
  - `Store::set_setting_i64_durably` does it, as the fetch queue's writes are done. The store's other commits keep `NORMAL`.
  - **Cost:** one sync at each start.
- **No schema, API, wire or UI change.**

## Tests
- **Two tests show the write is synced.** Each reads the connection's `synchronous` setting as the row is written:
  - `crates/store/src/sources.rs`: `a_setting_can_be_written_durably`
  - `crates/pipeline/tests/remote_intake.rs`: `a_start_saves_its_epoch_durably`
- **A failed write fails the start:** `a_start_that_cant_save_its_epoch_fails`, in the same file as the second.
- **M8-CHAOS-2's crash can now come after a key changed hands since the last save** (`crates/crawler-sim/tests/chaos_x2/`). This doesn't show durability: the crash is a killed process, not a lost power supply.
  - **The step:** a worker holds a key when the fetch queue is saved. It's killed and starts again without the key, which goes to another worker. That one fetches it if the coordinator can reach it, and then the coordinator crashes. Half the crashes have this step, drawn from a random stream of its own, so the rest of each seed's plan is as it was.
  - **The ledger's rule for a restart:** a lease comes back only if the saved row names it and no remote worker was given the key after it. A saved row names no holder only if its key's lease has changed or ended since the save. A key held at the crash under a row like that goes to the built-in worker.
  - **Why the rule isn't "only a lost key's lease comes back":** the step ticks the coordinator, which can expire a silent worker's lease between the save and the crash. If nobody was given that key since, its lease rightly comes back.
  - **Its own tests** (`ledger.rs`): `a_key_that_changed_hands_never_goes_back`, `only_the_last_remote_lease_may_come_back`, `only_the_same_remote_lease_is_kept`, and a new case in `a_crash_loses_only_what_its_step_did`.
  - **Smoke seeds:** unchanged. Four of the five have the step, and the run fails if no key changed hands in any of them.
- **Runs:** long seeds 0x0..0x100, all 256 passing, four sets side by side, with 433 crashes. 593 keys changed hands before a crash, in 153 of the seeds. Two of the planned moves had no second worker to take the key.
