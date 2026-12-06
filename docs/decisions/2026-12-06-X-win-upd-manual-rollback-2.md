# X-win-upd-manual-rollback-2 decisions

The second part of X-win-upd-manual-rollback: Windows' manual Roll back, wired for the MSI service (architecture §12.2). Part 1 (`2026-11-12-X-win-upd-manual-rollback.md`) built the helper's side, and its "What's left" list was the task list here. The runner made these calls by message at step 0.

## 1. The scrub before restore was already built, and its order stays
- **Every MSI rollback, a manual one included, already scrubs the snapshot it restores.** Held finding S8-28 did this (`2026-11-29-X-sec-S8-28.md`). A manual Roll back takes the same five steps as a failed probation's, so it takes that path. This slice adds no scrub of its own.
- **The order, kept as S8-28 built it (runner's ruling):**
  1. the service stopped and disabled;
  2. the recorded snapshot checked again (`manual_snapshot`);
  3. the marker written;
  4. the service started for the scrub alone, under its own account (`--restore-scrub`, `scrub_start`, `purge_for_restore` against the live store opened read-only), then stopped and disabled again;
  5. the snapshot checked again: exactly the recorded one;
  6. its SHA-256 taken through the pinned data folder;
  7. the rename.
- **Why not the brief's "the service scrubs, then asks the helper".** S8-28's order scrubs after the service has stopped and right before the hash. Nothing can write the snapshot between the scrub and the restore, and SYSTEM still never opens the store. With the brief's order, the running service could write after its own scrub and before the helper's hash.
- **A scrub that fails halts** with the store and the snapshot kept, as for every rollback. Through the new request too: `a_rollback_request_whose_scrub_fails_halts_with_the_store_kept`.

## 2. The helper's `rollback` request
- **`msi::Request` gains `action`** (`install` by default, or `rollback`). It's still format 1, with `deny_unknown_fields`. An install's request is written exactly as before (no `action`).
- **A rollback request carries `format`, a new `id`, `version` (the running version), `channel` and `action`.** The channel is required by the struct, and the helper ignores it for a rollback. An install's `unattended` set on one is refused (`request_fields`), and so is any unknown field, so nothing is silently extra (runner's ruling).
- **The helper's run** (`helper::run`): after `resume` and the once-only check (`handled.json`), a rollback request goes to `rollback::manual`.
  - It's refused (`request_version`) unless `version` is the running version.
  - Nothing else in the request is used. What's rolled back, the MSI and the snapshot come from staging alone (`installed.json`, the pins), which only SYSTEM and Administrators can write (PK-win-upd-3).
- **Only a fresh request is acted on.** A rollback request whose file is older than an hour (`helper::ROLLBACK_FRESH`) is refused (`request_stale`). Roll back is asked for now or not at all, so one the helper never got to (a task start that never ran) can't restore a weeks-old snapshot at a later boot.
  - The service can set the file's time. That only gets its own request refused, or makes fresh one it could write again anyway.
- **A refusal is answered and logged.** `manual`'s refusals become `msi::Refusal::ManualRollback`, with the codes `busy`, `no_previous_version`, `snapshot_missing` and `io`.
  - `result.json` says `refused` with that code, and its `detail` gives the reason.
  - A **Warning** (event 901) says the version and the code, with fixed text and a pointer to `updates\result.json` (`manual_refusal_event`). Never a path or a reason: the Event Log rule (X-event-log-followups), since the store's reasons hold staging paths.
  - Halts keep part 1's manual wording (event 900, "Lodestar's manual rollback from X to Y …").
- **The answer's id is the journal's,** `manual-<request id>`, however the run ends (a resume answers with the journal's id too). The service matches its request to the answer by that id (`Request::answer_id`).
- **The history records a manual Roll back as Unix does:** `rolled_back`, reason `manual`. Before, `windows::history::entry_for` dropped any answer whose id failed `msi::valid_id`, and `manual-…` does. It now strips the prefix and checks the rest.
  - **Only from this version on** (review I1): the history is read by the version rolled back to. One that predates this change still drops `manual-` answers, so its history leaves the rollback out. The guide says so; the version left stays skipped either way: the helper that rolls back writes `skipped` itself (`check::add_skip`).
- **The helper removes a Roll back's request once the service is stopped and the marker written** (review P5, then I-new). The version rolled back to may predate `action`, and its helper would refuse to parse the request at every boot. Not earlier: until then, the unanswered request is what keeps the service from handing an install over (one would survive the rollback, and the older helper would install it) and the command line from asking again. It's removed only if the file still holds the journal's request (`helper::remove_manual_request`). A handled one found again is removed too. The answer still carries the id, and `handled.json` the request's.
- **An unanswered Roll back counts as waiting for an hour** (`ROLLBACK_FRESH`, after which the helper refuses it), not the 24 hours an install's request does, which cuts how long a request left by a crash keeps installs `busy`.

## 3. The service's Roll back
- **The helper publishes a display-only copy of its plan**, `<data>\updates\rollback-plan.json` (`msi::PlanCopy`: `from`, `to`, `snapshot`).
  - It comes from `rollback::manual_plan`: the record, the kept MSI and the snapshot, all checked by the helper.
  - It's written through the pinned `updates` handle, as `result.json` is, next to every answer. That's a passed probation, a finished or halted rollback, an automatic rollback, and a rollback request.
  - It's removed when there's nothing to roll back.
- **The helper never reads the copy** (runner's ruling).
  - `the_helper_never_reads_the_plan_copy` checks the helper's code: `msi::PLAN` is named only where it's written or removed, and `rollback.rs` never names it.
  - `the_plan_copy_is_written_for_the_service_and_never_read`: a copy that names another version and snapshot changes nothing the helper does.
- **`rollback` in `GET /updates` (MSI only):**
  - `available` when the copy's `to` is the running version, its `from` is older, and its snapshot (if any) is a pre-migration snapshot beside the store that's still there;
  - and no request is waiting unanswered, no install is under way, no rollback marker is in `bin`, and no check holds the lock.
  - Otherwise `reason` is `no_previous_version`, `snapshot_missing` or `busy`.
  - `to_version` is `from`; `restores_store` is whether there's a snapshot.
  - The portable build, and a kind that isn't known, keep `not_built_yet`.
- **`lost_torrents`:** the live store's torrents with an id above the snapshot's highest: the torrents stored since the snapshot was taken, as served. One still waiting for its lists (`flags::UNSERVED`) was never shown, so it isn't counted, and the read meets the store's rule for raw SQL on `torrents` (`store/tests/serving_reads.rs`).
  - The snapshot is opened **immutable** (`lodestar_store::open::open_immutable`, `mode=ro&immutable=1`; runner's ruling and grant of `crates/store/src/open.rs`). Nothing is written to it or beside it (no `-wal`, `-shm` or `-journal`), so the helper's scrub, hash and rename find it as it was.
  - The live store opens read-only as everywhere else.
  - The count is reused for 30 s. It's null when the store is kept, or on any open or query error. Roll back stays offered.
  - Immutable reads take no lock, so a snapshot another connection holds is still counted. Nothing writes a snapshot outside a rollback, and the marker makes a rollback `busy`.
  - It differs from Unix, which counts the highest id since the update less the one before it, deletions included. Windows counts the rows still there, which matches the dialog's "removes N torrents". Ids are `AUTOINCREMENT`, so none is reused.
- **`POST /updates/rollback`:**
  1. checks it's offered;
  2. takes the one-check lock and checks again;
  3. records the helper's last answer;
  4. writes the request (`msi::request_rollback`, which first removes what an earlier install left in `updates\`);
  5. starts the helper's task;
  6. publishes `restarting` with the version it goes to.
  - If the task won't start, the request is taken back (`helper_unavailable`): Roll back is asked for now or not at all.
  - Until the helper answers, Roll back is `busy`, and installs wait as for any request (`helper_busy`).
  - It looks for the answer every 2 s. A rollback that goes ahead stops the service, and the look with it. A refused one is published at once as `failed`, with its code, so the screen doesn't stay at `restarting`.
  - A request the helper never answers is taken back, not left for a later boot: once the hand-over guard lifts (30 minutes) or the request counts as stale (24 hours). The helper refuses one over an hour old anyway. A stale one is removed only if the file still holds that request (review P3), so one written since stays.
- **A switch to Off or a pause leaves a rollback request.** It isn't an install. Before, `withdraw` removed whatever request was waiting.
- **The Updates screen needs no change.** Roll back's confirmation already says what comes back and what's lost (`to_version`, `restores_store`, `lost_torrents`).

## 3b. `lodestar rollback --update` on Windows
- **It asks for the same rollback** (`check::rollback_offline`, called by `cli/rollback.rs` on Windows). It runs from a command prompt an administrator opens, against the MSI's data folder.
  - It reads the plan copy as the service does (`plan_copy`, shared with the service's Roll back), and is refused while a request waits or a rollback's marker is there.
  - **"A request waits" is the service's rule, one free function (`check::waiting`), used by both** (runner's review, B1): no answer with the request's `answer_id()` yet, or a blocked install's answer (the helper retries it), and the file younger than 24 hours. An answered request stays in `updates\` until the next one replaces it, so the file being there says nothing. The first build refused right after any update that passed.
  - **It asks again after the confirmation** (review P2), which waits on the administrator: an install the service handed over meanwhile isn't replaced. The service takes no lock it could share. A hand-over in the moment between that check and the write would lose its request; the service then takes the install up again at its next check. Cheap enough to leave.
  - It shows where it goes and what's lost, asks (or `--yes`), then writes the request and starts the helper's task (`schtasks /Run`).
  - If the task won't start, it takes the request back.
- **The helper decides as for any request.** The command only asks; it adds no right.

## 4. Accepted residual: who can ask for a Roll back (runner's ruling, for the owner under §2.19)
- **The trigger.** Anything that can write `<data>\updates\request.json` and start the task can ask for a Roll back without the user: the service's account, or something running as it. The web page asks for the password; the request file doesn't.
  - It gets only what the helper would offer anyway: one step back, to the version a passed probation recorded in staging, with its SYSTEM-pinned MSI.
  - The snapshot is scrubbed, the request id is acted on once, and the helper decides from staging alone (PK-win-upd-3 holds: nothing in the data folder decides).
  - It's the same pattern as install requests.
- **No time bound when there's no snapshot.** An update that didn't migrate the store took no snapshot. Its record then lasts until the next install that passes, with no 90-day bound.
- **The version rolled back from stays skipped** (`manual`, which the user can't undo) until a newer release is offered.

## 5. What else changed
- **`crates/store/src/open.rs`: `open_immutable`** (the runner's grant: one self-contained function after the module's others, and its test). It uses a `file:` URI with `?`, `#` and `%` escaped, `READ_ONLY | URI`, the store's settings (`harden`), and `open_file`'s split for a newer schema.
  - A path that isn't Unicode is refused, never opened as another file.
  - Its doc says it's only for display-only reads of a file nothing writes meanwhile, never the live store (runner's condition).
- **Comments** in `update/mod.rs` (runner's grant, one line), `windows/mod.rs` and `windows/check.rs`: only the portable build's Roll back is still `not_built_yet`.
- **The user guide** (§4.8, user-docs skill): Roll back by hand on the MSI service, when it's offered (with or without a snapshot), what it restores and removes, `lodestar rollback --update` for an administrator, and event 901 when the helper won't roll back. The portable ZIP has no Roll back yet. `docs/user/revisions.md` 3.20.
- **Left as it is:**
  - `cli/update_helper.rs` exits with a failure code after any rollback, a manual one included. It's Task Scheduler's last result only.
  - A refused `snapshot_missing` also removes the plan copy, so Roll back then shows `no_previous_version`; the `failed` event said why.
  - The API's `not_built_yet` reason stays documented: the portable build still gives it.

## 6. Tests
Each fails with its part of the change taken out. All run in CI's Windows job too (a fake `System`). No fixed sleeps.
- `crates/lodestar/src/update/windows/msi.rs`: `a_rollback_request_says_only_rollback`.
- `crates/lodestar/src/update/windows/rollback.rs`, through the helper's run:
  - `a_rollback_request_rolls_back_once`;
  - `a_rollback_request_is_refused_with_its_reason`: each refusal, including a stale request; the Warning is the fixed text, and the reason is in the answer;
  - `a_rollback_request_whose_scrub_fails_halts_with_the_store_kept`;
  - `a_rollback_request_restores_a_scrubbed_store`: a purged source's credentials and consent, and hashes deleted since, don't come back (`restore_scrub::fixture`);
  - `the_plan_copy_is_written_for_the_service_and_never_read`;
  - `a_resumed_install_that_passes_publishes_the_plan_copy`: on Windows the run that passes probation is a resume (the install ran in the helper's copy);
  - `the_helper_never_reads_the_plan_copy`: in the helper's modules, the copy's name appears only where it's written or removed (CRLF-safe, for the Windows checkout).
- `crates/lodestar/src/update/windows/helper.rs`: `a_refused_manual_rollbacks_warning_has_a_fixed_shape`.
  - (`busy` can't reach a request, because a journal is finished first; part 1's `manual_rollback_refuses_what_it_cant_do_safely` has it.)
- `crates/lodestar/src/update/windows/history.rs`: `a_manual_rollbacks_answer_is_recorded_as_manual`.
- `crates/lodestar/src/update/windows/check.rs`:
  - `roll_back_is_offered_from_the_helpers_plan`, with real stores, and no file appearing beside the snapshot;
  - `roll_back_says_why_it_isnt_offered`;
  - `roll_back_asks_the_helper`: the request, busy until answered, Off leaving it, a refusal published once, and a request never taken taken back;
  - `the_command_line_roll_back_asks_the_helper_once_confirmed`.
- `crates/store/src/open.rs`: `an_immutable_open_writes_nothing_beside_the_file` (a WAL-mode store; bytes, mtime and the folder unchanged; a path with `#` and `%`, and `?` off Windows).
- **The owner's manual M6 check,** on a real service: the steps are in the PR description. Nothing was run on the owner's machines.
