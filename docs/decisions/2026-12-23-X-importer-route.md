# X-importer-route decisions

`lodestar import egress set` and `clear` work whether or not a Bitmagnet import has run. This file replaces one point of `2026-12-18-X-importer-proxy-login.md`, under "The store write": "The importer has no row in `sources`", and the refusal it led to.

## What was wrong
- **An import gives the importer a row.** `run_job` and `bind_legacy_cursor` (`crates/lodestar/src/cli/import.rs`) register `bitmagnet` in `sources`, because every torrent an import stores names its source. v0.5.1's import did too.
- **`Store::set_plugin_egress` refused any plugin with a row,** so after the first import the route couldn't be set, changed or cleared, and a saved login couldn't be changed or removed. After an import with v0.5.1, which had no `import egress`, neither could be saved at all.

## What the code does
- **The importers' own ids are let through:** `IMPORTERS` in `crates/store/src/sources.rs`, a constant list, today only `bitmagnet`. No plugin of that id runs in the server, so nothing else edits its route or login, and there's no check of its own to go around.
- **The refusal stays for every other registered plugin,** and it matches the whole id. A registered source's settings and credentials still go through their own checks.
- **The row's state doesn't matter.** Nothing in the app can disable or purge the importer today. If something did, the purge would drop the route and the login, as it does any source's; one saved afterwards is a new choice, and `clear` removes it.
- **`lodestar import remove` leaves the route and the login.** They belong to the importer, not to one job, and another import may need them. `lodestar import egress clear` removes both, with Lodestar stopped, and the import guide now says so.
- **A backup or snapshot made while a login was saved still holds it, sealed,** and restoring one brings it back. That's so for every source's login, and `secrets.key` isn't in backups.
- **Unchanged:** the rows, how they're sealed, the exclusive hold on the store, and the rule that a login is never kept for another proxy.

## Tests
- `crates/store/src/sources.rs`: `a_registered_importers_egress_and_login_are_saved`, for each state of the row, and that an id which only starts like an importer's is refused. `a_registered_source_is_refused` is unchanged.
- `crates/lodestar/src/cli/import/tests.rs`, module `proxy_login`. Each sets a route with a login, another login, and none, then clears; the import's connection signs in through the fake proxy; no saved name is left.
  - `the_route_and_login_change_after_an_import_has_registered_it`: registered as `run_job` does it, and through `bind_legacy_cursor` with a login saved before, which `import remove` leaves in place.
  - `the_route_and_login_are_saved_in_a_store_v051_imported_into`: the committed store the released v0.5.1 left after a Bitmagnet import (`tests/fixtures/v051`).
- **Not in CI:** `crates/lodestar`'s tests have no PostgreSQL. Checked by hand on 2026-12-23Z: this build imported the v0.5.1 fixture's six synthetic torrents from a local PostgreSQL 16, then `set` saved a route and a login, `set` replaced the login, `remove` left both, `set direct` dropped the login and `clear` removed the route.
