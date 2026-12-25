# X-cmp-first-start decisions

A companion that Lodestar installs starts under the packaged Linux service, and one that doesn't start says how far it got. Decided by the runner (2026-12-25), from X-cmp-real-smoke. No release has a build of a companion yet, so none is affected.

- **Each folder the sandbox grants is opened one part at a time from `/`,** never through a link, wherever Lodestar runs. Not with `openat2`, which does it in one call: systemd refuses that call in a service with `RestrictSUIDSGID=`, which `DynamicUser=` turns on. One way everywhere means the tests run what you run.
- **Nothing is loosened.** The unit is as it was, a folder that has to be there still has to be, and nothing starts without the sandbox level you confirmed. The downloads folder is opened the same way, so on Linux that check no longer depends on the system.
- **A start that doesn't get well has a code:** `start_not_made` (no process), `start_ended` (it ended by itself) or `start_no_answer` (it runs and doesn't answer). It's the answer to the install or update, `CompanionFailure.code` on the row, and in a new event, `companions.start_failed`.
- **An install that was undone keeps its reason and its log** on the row until the next try or a restart of Lodestar. What the program printed is shown only there, to an administrator, with stored passwords and keys taken out. Lodestar's own log gets the code and the exit code, never the program's words.
- **A start that has been given up on is told at once,** not after the health check's two minutes.
- **The API change is additive:** three values of `CompanionFailure.code`, and of an install's refusal. No schema change.
- **A new test-only dependency,** `seccompiler`: it stands in for systemd's filter, so the start is tested as the service runs it, with containment on.

## Tests
- `crates/companions/src/supervise/limits_linux.rs`: `a_path_is_opened_with_no_link_on_the_way`.
- `crates/companions/tests/limits.rs`: `a_companion_starts_where_systemd_takes_openat2_away`, `a_granted_folder_swapped_for_a_link_is_never_followed`.
- `crates/companions/tests/{manager,supervised,supervise}.rs`: `a_start_that_never_got_well_says_how_far_it_got`, `a_start_that_is_never_made_is_told_early`.
- `crates/lodestar/src/companions.rs`: `natively_no_link_is_followed_on_the_way`, `an_undone_install_still_says_why`.
- `web/src/lib/features/settings/companions/companions.test.ts` and `web/src/lib/features/wizard/companion/install.test.ts`: the words for each code, and the log of an install that was undone.
