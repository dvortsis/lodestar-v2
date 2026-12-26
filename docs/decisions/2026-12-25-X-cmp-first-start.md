# X-cmp-first-start decisions

A companion that Lodestar installs starts under the packaged Linux service, and one that doesn't start says how far it got. Decided by the runner (2026-12-25), from X-cmp-real-smoke. No release has a build of a companion yet, so none is affected.

- **Each folder the sandbox grants is opened one part at a time from `/`,** never through a link, wherever Lodestar runs. Not with `openat2`, which does it in one call: systemd refuses that call in a service with `RestrictSUIDSGID=`, which `DynamicUser=` turns on. One way everywhere means the tests run what you run.
- **Nothing is loosened.** The unit is as it was, a folder that has to be there still has to be, and nothing starts without the sandbox level you confirmed.
- **A start that doesn't get well has a code:** `start_not_made` (no process), `start_port_taken` (another program holds its port), `start_ended` (it ended by itself) or `start_no_answer` (it runs and doesn't answer, also when its health checks stopped it for that). It's the answer to the install or update, `CompanionFailure.code` on the row, and in a new event, `companions.start_failed`. That one names the exact cause of a start that wasn't made, such as `launcher_landlock`, and it's logged too when Lodestar gives up on a companion that ran before.
- **A program that ends at once counts as started,** so its exit code and its log are kept. Only the launcher's own exit codes mean that the launcher failed. Nothing starts without its sandbox that way: by then the process is dead, and a live one still has to be seen running the companion's program, as before.
- **`start_port_taken` is for a port that's in use.** If the companion ended by itself first, that's the reason given. A port that Windows refuses without saying it's in use is `start_not_made`.
- **Its log may hide a line.** One about a missing library has a path in it, and shows as `[hidden]` unless the live log shows every kind of data. That rule is as it was.
- **An install that was undone keeps its reason and its log** on the row until the next try or a restart of Lodestar. What the program printed is shown only there, to an administrator, with stored passwords and keys taken out. Lodestar's own log gets the code and the exit code, never the program's words.
- **A start that has been given up on is told at once,** not after the health check's two minutes.
- **The API change is additive:** four values of `CompanionFailure.code`, and of an install's refusal. No schema change.
- **A new test-only dependency,** `seccompiler`: it stands in for systemd's filter, so the start is tested as the service runs it, with containment on.

## Tests
- `crates/companions/src/supervise/limits_linux.rs`: `a_path_is_opened_with_no_link_on_the_way`.
- `crates/companions/tests/limits.rs`: `a_companion_starts_where_systemd_takes_openat2_away`, `a_granted_folder_swapped_for_a_link_is_never_followed`.
- `crates/companions/tests/supervise.rs`, through the supervisor: `crashes_back_off_then_need_attention_until_restarted`, `nothing_starts_until_its_preparation_worked`, `three_failed_health_checks_restart_it`.
- `crates/companions/tests/supervised.rs`: `a_start_that_is_never_made_is_told_early`, `a_held_companion_fails_its_health_check_at_once`.
- `crates/companions/tests/manager.rs`: `a_start_that_never_got_well_says_how_far_it_got`, `a_refused_listener_is_told_ahead_of_the_start`, `a_removal_forgets_why_it_didnt_start`.
- `crates/lodestar/src/companions.rs`: `natively_no_link_is_followed_on_the_way`, `an_undone_install_still_says_why`, `an_undone_installs_row_has_its_reason_and_its_log`, `serve_wires_the_supervisor_and_shuts_it_down`.
- `web/src/lib/features/settings/companions/companions.test.ts` and `start-missing.test.ts`, `web/src/lib/features/wizard/companion/install.test.ts`, `web/e2e/companions.routes.test.ts`: the words for each code, a dialog closed meanwhile, and the log of an install that was undone.
