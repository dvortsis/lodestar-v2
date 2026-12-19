# X-companion-sandbox-start decisions

Follows X-sec-S6-16 (`docs/decisions/2026-12-16-X-sec-S6-16.md`), which shows the sandbox level at install. This slice holds each managed companion to the level its install was confirmed at, at every launch, and adds the guide. The runner made the calls marked below at step 0 (2026-12-18Z); it flags them to the owner under `docs/owner-decisions.md` §2.19.

## The record (runner call)
- **One file per companion,** `<data>/companions/<id>/sandbox.json`, beside the journal:
  `{"format":1,"level":"partial","accepted":false}` (`crates/companions/src/sandbox_record.rs`).
  - `level` is the confirmed level.
  - `accepted` says whether you gave an explicit acknowledgement: an install at `none`, or accepting a lower level.
- **Not a field of `state.json`.** The journal reader refuses unknown fields, so a build rolled back by an update would read every new journal as `bad_state` and refuse the companion. Older builds ignore the separate file.
  - One cost: an older build's uninstall leaves `sandbox.json` behind, so the folder stays, as it does for any file it doesn't know.
- **No store schema change and no migration.**
- **Written atomically,** as the journal is: a 0600 temporary file, fsync, rename, then an fsync of the folder. The journal's writer is now `state::write_atomic`, shared by both.
- **When it's written:**
  - **Install and update:** just before the journal's `begun`, after the acknowledgement check, with the level the manager offered.
    - A failed write leaves no operation journalled, so nothing is wedged `busy`.
    - `accepted` is recorded only at `none`, where an acknowledgement was needed.
    - An update counts as confirming the level its dialog shows. So updating a held companion clears the hold, and a failed or rolled-back update keeps the record it wrote. The guide says so.
  - **Accepting a lower level:** see "Accepting a lower level" below.
  - **First launch with no file** (installed before this change): the level it gets is recorded, `accepted: false`, and it starts. Nothing running is stopped; the check runs only at launch.
- **Leftovers:** a folder holding only `sandbox.json`, `sandbox.json.tmp` or the journal's temporary file is a leftover of a first install, or of an older build's uninstall. It's removed, as a lone journal temporary file was, and never blocks an install.
- **Removed with the companion:** a first install rolled back removes it among Lodestar's own files (`remove_own`); an uninstall removes the whole folder.

## The check (runner call)
- **Levels compare by level alone:** `full` > `partial` > `none` (`Level::covers`). A different reason at the same level needs nothing, and neither does a level that rises.
- **A record that can't be read holds the companion.** That covers a link, a file over 1 KiB, malformed JSON, an unknown format or level, and an I/O error.
  - It's never treated as missing, so it never gets the first launch's write.
  - Only an absent file is treated as missing.
- **Where:** `Inner::sandbox_gate`, called by `Manager::begin` for serve's start, a restart and a regenerate, and by `Manager::launch` for an install's own launch and the restart after a rollback. Both checks run before `Run::start`, so nothing is spawned and no sandbox is prepared. Windows has no other gate.
- **The supervisor's own restarts** reuse the spec prepared at that launch. On Linux the plan pins the level `host_sandbox()` gave at `prepare`, which is at least the confirmed one, and the launcher exits 124 `below_level` when Landlock gives less. Landlock's ABI can't change without a reboot, and a reboot restarts Lodestar.
- **Refusal:** `Refusal::SandboxDropped`, code `sandbox_level_dropped`. Health is published as unhealthy, unless the companion still runs from an earlier start.
- **Regenerate** and a **route change's restart** refuse with the same code. The OpenAPI descriptions name it. The screen hides **Restart** while a row is held, and the held panel's **Start at this level** replaces it.
- **Log (runner call):** a dedicated event, `companions.sandbox_dropped`, at Warn, with the fields `companion`, `confirmed` (`full`, `partial`, `none`, or `unreadable`) and `now`. It follows the catalogue's rules (§12.1; owner §2.11): it's user-controlled like every non-required event, and it carries labels only.

## Accepting a lower level (runner call)
- **API:** `POST /companions/{id}/restart` takes an optional body, `{"accept_unsandboxed": true, "level": "<level shown>"}`. The change is additive.
  - No body, `null` or `{}` is a plain restart, as before.
  - `accept_unsandboxed` and `level` come together. One without the other, an unknown level or an unknown field is `422 bad_body`, before the manager is asked.
  - The route's same-origin JSON check and admin session are unchanged.
- **Manager (`Manager::accept_sandbox`):**
  - It claims the companion's slot, so another operation makes it `busy`.
  - It is refused `sandbox_level_dropped` unless the level named is exactly the one this computer gives now (runner, review of #1551). The record never holds a level you weren't shown, nor one below this computer's, which a later drop to it would then start without asking.
  - It records the level shown, with `accepted: true`, only when the companion is held. Otherwise it writes nothing.
- **Row:** two new fields, both additive.
  - `sandbox_confirmed`: the recorded level, null when there's no record or it can't be read.
  - `held`: `"sandbox_level_dropped"`, or null.
- **Screen (`Held.svelte`, loaded only for a held row):**
  - It shows both levels and the warning for the level now.
  - It has the install's own checkbox, and **Start at this level**, which stays disabled until the box is ticked.
  - It sends the level the row showed. A `sandbox_level_dropped` refusal reads the row again, and a new level starts unticked.
  - At `full` (a record that can't be read), the box confirms the level instead of saying the companion could read Lodestar's data.
  - If the panel's chunk fails to load, the row still shows the held title.
- **CLI:** `lodestar companion accept-sandbox <id>`, with the server stopped. It prints the confirmed level and the current one first. `--accept-unsandboxed` then records the level it printed, and the companion starts with the next serve.

## Size budgets (runner, §2.26)
`Held.svelte` is measured as one of the companions parts, loaded on demand (`settingsCompanionsParts`). Each limit is the `npm run size:ci` measurement plus 0.25 kB:

| Entry | Old limit | New limit | Measured |
|---|---|---|---|
| Settings companions parts (on demand) | 33.23 KB | 35.16 KB | 34.91 kB |
| Sources companion chip and setup (on demand) | 31.18 KB | 31.48 KB | 31.23 kB |
| Settings CompanionsScreen (first view) | 34.22 KB | 34.46 KB | 34.27 kB (34.21 kB at the ruling; the held row's fallback title added 60 B since) |

## Grants (runner)
- `crates/api/tests/companions_guided.rs` and `crates/api/tests/companions_egress.rs`: compile fixes only. Their fakes' `Companion` literals gain the two new fields, and the egress fake's `restart` takes the new parameter.
- `web/e2e/companions.routes.test.ts` and `web/e2e/ui-checks/focus-return.keyboard.test.ts`: the two new fields in their mock companion rows, for the e2e typecheck. Compile fixes only.
- `docs/user/index.md`: regenerated by the docs tool's sync for the `sandbox` and `accept-sandbox` index terms.
- `crates/lodestar/src/settings/golden/logs_catalog.txt` (blessed) and `web/src/lib/features/settings/logging/{event-names,messages}`: the new event.
- `web/src/lib/api/openapi.json` and `schema.d.ts`: regenerated.

## Tests
- `crates/companions/src/sandbox_record.rs`, module `tests`:
  - `a_record_round_trips`
  - `a_bad_record_is_never_read_as_missing`
  - `the_journal_reader_ignores_this_file`
- `crates/companions/src/supervise/limits.rs`, module `tests`: `levels_are_ordered_full_partial_none`.
- `crates/companions/tests/manager.rs`:
  - `an_install_and_an_update_record_their_confirmed_level`
  - `a_lower_level_holds_the_companion_until_it_is_accepted` (start, restart and regenerate refused, nothing started, the event logged, accepting above or below the level now refused, accepting the level shown starts it, a rise or the same level with another reason needs nothing)
  - `a_companion_without_a_record_gets_one_at_its_first_launch`
  - `an_unreadable_record_holds_the_companion`
  - `accepting_a_level_needs_an_installed_companion`
  - `an_installs_own_launch_is_held_to_the_record` (the launch's own gate: it fails with that gate removed)
  - `a_failed_record_write_leaves_nothing_in_progress`
  - `a_leftover_sandbox_record_never_blocks_an_install`
  - `accepting_a_level_waits_for_other_operations`
  - `an_acknowledgement_is_recorded_only_at_none`
- `crates/api/tests/companions.rs`: `a_restart_accepts_a_lower_level_only_when_it_names_it`.
- `crates/lodestar/src/companions.rs`, module `tests`:
  - `a_held_companion_says_why_and_a_restart_accepts_the_level_shown`
  - `sandbox_levels_map_both_ways`
- `crates/lodestar/src/cli/companion.rs`, module `tests`: `accept_sandbox_shows_both_levels_first`.
- `crates/lodestar/src/cli/mod.rs`: `companion_confirmation_is_explicit` also parses `accept-sandbox`.
- `web/src/lib/features/settings/companions/companions.test.ts`, "a companion held below its confirmed sandbox level".
