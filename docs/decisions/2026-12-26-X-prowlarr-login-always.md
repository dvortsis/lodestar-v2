# X-prowlarr-login-always decisions

Prowlarr, when Lodestar runs it, always asks for a login (owner, 2026-12-26). It's the simpler and stricter default. This replaces the owner's decision of 2026-12-22, which offered a choice (`2026-12-23-X-sec-S6-05-b.md`). No release has that choice. It also replaces what `2026-12-23-X-cmp-pins.md` says of changing the setting, of the host list filled in with it and of its texts, and what `2026-12-25-X-cmp-service-folder.md` says of saving it again.

- **Nothing about whom to ask can be set.** `PUT /companions/{id}/login` is gone, with `ask` in `CompanionLogin` and the types `LoginAsk`, `CompanionLoginRequest` and `CompanionLoginChanged`. A request to it is answered as any unknown route is (404, `no_route`). The error codes `login_restart_failed` and, as a refusal, `login_not_saved` went with it; `login_not_saved` stays as a reason in `CompanionFailure`.
- **What an earlier build saved is read as Always.** With a `login.json` in Prowlarr's folder, its settings file is set back ahead of the next start, and its running settings too if they say otherwise. The page has to turn away a request without a login, or Prowlarr is stopped, as at every start. Then the file goes. The row doesn't say that you changed something.
- **The hosts Lodestar itself filled in with that choice** (`127.0.0.1,localhost`) are cleared as before. A list of your own stays.
- **As before:** the login itself, setting it back when it was changed in Prowlarr, and the page's address, which each start sets.
- **Login setting shows only for a login you made in Prowlarr.** Behind it is "Use Lodestar's login instead", all that's left there. For Lodestar's own login the row says whom to sign in as.
- **A Prowlarr you run yourself** isn't touched.
- **Size limits** (`web/.size-limit.mjs`): the login setting's entry goes from 7,860 to 2,200 B (2,090 measured), and the route editor's from 6,240 to 5,700 B (5,597).

## Tests
- `crates/companions/tests/gate.rs`: `everyone_is_asked_whatever_was_saved_before`, `the_login_setting_is_kept_while_it_runs`, `one_whose_stored_key_doesnt_open_is_stopped`.
- `crates/companions/src/login_ask.rs`: `a_choice_from_before_is_read_and_removed`, `anything_else_is_no_choice`.
- `crates/companions/tests/credentials.rs` and `configure.rs`: `prowlarrs_hosts_are_yours`, `a_prowlarrs_own_hosts_are_kept`.
- `crates/api/tests/companions_egress.rs`: `whom_a_login_is_asked_of_cant_be_set`.
- `crates/lodestar/src/cli/backup.rs`: `a_backup_holds_no_companions_login_choice`.
- `web/src/lib/features/settings/companions/companions.test.ts` and `web/e2e/companions.routes.test.ts`: the row and the panel without a choice.
- `tools/companions-smoke/`: with the real Prowlarr on Linux and Windows, a start on what an earlier build left.
