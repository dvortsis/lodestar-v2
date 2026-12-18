# X-importer-proxy-login decisions

The Bitmagnet importer signs in to a SOCKS5 proxy with the login saved for it, and `lodestar import egress` saves its route and that login. The runner made the calls below at step 0 (2026-12-18Z). This file replaces one line of the 2026-12-17 decisions on the Bitmagnet importer's egress, "No credentials": a proxy that asks for a user name and password now gets the saved login, and is refused only when none is saved.

## What the code does
- **The login is read the way the server reads every source's.**
  - **The read:** `SourceCredentials::socks5_now("bitmagnet")` gets the two sealed rows (`egress.socks5.username`, `egress.socks5.password`) and opens them with the key file in the data folder (`<data dir>/secrets.key`, `SecretStore::open_or_create`). The server passes the same folder (`services.rs`), so there's no new storage, no plaintext copy and no new key file.
  - **Lending the store:** the import verbs hold the store exclusively (SQLite's exclusive locking mode, with a write taken), so no second connection can open beside it. The verb lends the `Store` it holds to the credentials for the one read, in an `Arc<Mutex<_>>`, and takes it back. The exclusive open is unchanged.
  - **Reads never create the key file (fresh review, runner grant in `crates/sources/src/consent.rs`).** The importer reads through the new `SourceCredentials::socks5_existing`, which adds an open-only step to `socks5_now`. With no key file, no saved login is `Ok(None)`, and a saved one is refused (`proxy_login_unusable`) with nothing written. With a key file, it reads as `socks5_now` does.
    - **Why:** an `inspect` beside a running server, run as root through `docker exec`, would otherwise write a root-owned key file the server can't open.
    - **What still creates one:** only the writing verb, `set --login-file`, which seals through `SourceCredentials::seal`. The server keeps `socks5_now`, unchanged.
    - **The remaining gap:** the key file's existence is checked just before it's opened, so one deleted in that instant would still be recreated. `SecretStore` has no open-only constructor, and `crates/integrations` isn't in this slice.
- **Only the CLI imports.** `inspect`, `start`, `resume` and `import-bitmagnet` all open the source through `open_source`. The server never opens one: it only marks a job whose process died as interrupted.
- **The route carries the login** (`Socks5Route.auth`) only for a SOCKS5 route. It is read before any lookup or connection.
  - **Methods offered:** `lodestar_integrations::net::socks::greeting` offers one method: user/password when a login is saved, "no login" when none is. A proxy can't downgrade a saved login to none (runner: keep it).
  - **No login, and a proxy that wants one:** `proxy_needs_login`, as before.
  - **A proxy that rejects the saved login, or won't take the login method:** `proxy_login_refused`. Nothing goes on to the database.
  - **Half a login, or one that won't open:** refused before anything is sent, with the fixed reason below.
- **`lodestar import egress`** (runner, option 2: imports run only from the CLI, so their route is set there):
  - `show` prints the route and `Proxy login saved: yes`, `no` or `incomplete`, never the values. It only reads: it works beside a running server, which shares the store, and beside a writing import verb, which holds the store to itself, it says so as `status` does (tested).
  - `set direct`, or `set socks5 HOST PORT auto|proxy|local`. The text is decoded with the reader the route uses (`EgressSetting::decode`) before anything is stored, and saved in its encoded form.
    - `--login-file PATH`, or `--login-file -` for standard input (the worker's `--token-file` convention), reads the user name and the password, one per line. Each is 1 to 255 bytes of UTF-8 (`consent::check_value`), at most 1 KiB is read, and nothing else is allowed. The values are sealed with `SourceCredentials::seal`.
    - No flag takes either value.
    - Route text that won't decode is refused without being quoted back. A word typed in the wrong place, such as after a flag, could be a password.
    - A leading UTF-8 byte-order mark (Notepad's) is dropped.
    - A SOCKS5 route to the same proxy (host and port) saved without a login keeps the saved one; `--no-login` removes it.
    - A route to another proxy without `--login-file` or `--no-login` is refused, so a login is never sent to a proxy it wasn't saved for (fresh review, 2026-12-18Z).
    - A direct route removes the login, and a direct route given a login is refused.
  - `clear` removes the route and the login.
  - `set` and `clear` take the store exclusively, so they refuse while the server runs.
- **A login file that others can read is refused** on Unix (any group or other permission bit). The check is on the file opened (its `metadata`), not on its path, so the file read is the file checked.
  - **File type:** only a regular file or a pipe is read. A folder or a device (a terminal, `/dev/null`) is refused as such.
  - **No path in errors:** an error never names the file, since a password typed in the wrong place could be its path. Clap's own errors are as clap makes them.
  - **Windows:** the file's permissions aren't checked, because reading ACLs there takes PowerShell, which this verb doesn't run. The guide says to pipe the login in on Windows.
- **Standard input (`--login-file -`):**
  - **Unix:** read through `/dev/stdin` as a file of its own, so no unzeroed buffer sits in between. A terminal is refused, so a typed password never shows on screen.
  - **Windows:** read through `std::io::stdin`, whose 8 KiB buffer isn't zeroed. A file opened from fd 0 there would need `unsafe`, which the workspace forbids.
- **Zeroing:** the read buffer is allocated at its full size (1 KiB + 1) inside `Zeroizing`, so it never moves and leaves an unzeroed copy.
- **The store write:** `Store::set_plugin_egress(plugin, egress, secrets_set, secrets_remove)` (runner, option a) writes `sources.egress.<plugin>` and the sealed rows, keyed by plugin name, in one transaction. The importer has no row in `sources`.
  - A plugin that has a row is refused (`Error::Invalid`): a registered source's settings and credentials keep their own checks. So is an empty name or one holding `/`, which ends a plugin's part of a credential key, as `register_source` refuses.
  - It takes sealed bytes only. The caller decodes the egress text; the store adds a cheap shape check (`direct`, or text starting `socks5 `).
  - A source registered later under the plugin id `bitmagnet` would read these rows. It would be the same proxy and the same login, so nothing leaks.
- **Secrecy:**
  - `SocksAuth` and the verb's `Login` print as `…` in `Debug`; the values are `Secret`s, zeroed on drop.
  - The bytes read from the file or standard input are held in `Zeroizing`.
  - No error quotes what it read.

## Strings
- `proxy_login_unusable`: "the login saved for the Bitmagnet importer's proxy can't be used (half of it is missing, or this install's key file can't open it), so nothing was sent [route_unavailable]".
- `proxy_login_refused`: a new `route_unavailable` label.
- A login file others can read: "the login file can be read by other users of this computer, so it wasn't used. Make it readable only by you (chmod 600 FILE), or pipe the login in with --login-file -".
- A login file that can't be opened: "the login file can't be read".
- Not a file or a pipe: "the login file must be a regular file or a pipe, readable only by you".
- Standard input that's a terminal: "standard input is a terminal, where the password would show as you type it: pipe the login in, or give a file readable only by you".
- A login that isn't two lines: "the login must be two lines, the proxy's user name and then its password, each 1 to 255 bytes of text, and nothing else".
- A login with a direct route: "a proxy login goes with a SOCKS5 route: `set socks5 HOST PORT DNS --login-file …`".
- An undecodable route: "that isn't a route: give `direct`, or `socks5 HOST PORT DNS` with DNS one of auto, proxy, local".
- A route to another proxy with a login saved: "the saved proxy login is for another proxy, so it isn't kept for this one: give this proxy's login with --login-file, or --no-login".
- `show`: "Route: <route>", or "Route: not set (the crawl's network interface if one is set, otherwise direct)", then "Proxy login saved: yes|no|incomplete". An incomplete login adds what to do.

## Tests
- `crates/lodestar/src/cli/import/route.rs`, module `tests`, against a login-checking SOCKS5 fake:
  - `a_saved_login_signs_in_and_only_the_login_method_is_offered`
  - `with_no_login_only_no_login_is_offered`
  - `a_proxy_that_rejects_the_login_is_refused_before_connecting`
  - `a_proxy_without_logins_gets_no_downgrade_from_a_saved_one`
  - `an_unusable_login_refuses_before_anything_is_sent`
  - `the_login_is_in_no_debug_or_refusal_text`
- `crates/lodestar/src/cli/import/tests.rs`, module `proxy_login`:
  - `a_saved_login_round_trips_and_an_import_signs_in_with_it`: `set` with a login, then `show` (no secret), the store's rows (sealed, no plaintext), and an import's connection signing in through the fake.
  - `a_route_keeps_removes_or_replaces_the_login_as_asked`: also covers undecodable text never being stored, and `clear`.
  - `half_a_login_or_one_that_wont_open_refuses_with_nothing_sent`
  - `a_login_file_others_can_read_is_refused`
  - `the_login_is_two_lines_and_no_error_quotes_it`
  - `the_command_line_takes_no_login`
  - `show_reads_beside_the_server_and_says_when_an_import_holds_the_store`
- `crates/lodestar/tests/import_egress.rs`, the real binary at log level `trace`:
  - `an_import_signs_in_with_the_saved_login_and_nothing_shows_it`: no output, and no file in the data folder besides the store and the key file, holds either value.
  - `a_login_file_others_can_read_is_refused_and_nothing_is_saved`
- `crates/sources/src/consent.rs`: `the_open_only_read_never_creates_a_key_file`.
- `crates/store/src/sources.rs`:
  - `an_importers_egress_and_login_are_saved_together`
  - `a_registered_source_is_refused`
  - `a_failed_save_changes_nothing`: a temporary trigger fails the login's write after the route's, and both stay as they were.

## Docs
`docs/operations.md`, "Importing from Magnetico or Bitmagnet" (the import guide) has a short procedure. The safe choice is called out: a file only you can read, deleted afterwards, or the login piped in.
