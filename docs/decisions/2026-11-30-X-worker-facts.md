# X-worker-facts decisions (#1252)

X-worker-facts adds three facts to each worker in `GET /workers`: the app version the worker reports, when its current session started, and a display name the admin sets. It also folds in the three follow-ups from WK-13b's review (#1243). It refines §19.2 and §19.7 of `docs/architecture.md`.

## The worker's version (protocol minor 2)

- **A new message, not a new `Hello` field (runner, 2026-11-30, step 0):** frames are postcard, which is positional, so a field added to `Hello` would break every older peer. `PROTOCOL_MINOR` goes to 2 and `ToCoordinator::About { version }` is appended as the last variant, so every older message keeps its tag (tested).
- **Sent once, right after `Welcome`, and only to a coordinator whose `Welcome.minor` is at least `MINOR_ABOUT` (2).** An older coordinator would stop the session over a message it doesn't know, so a new worker joining it sends none (tested).
- **The coordinator takes it only from a session whose `Hello` said minor 2 or later, at most once per session (runner).** An `About` from an older minor, a second one, or one that fails validation stops the session as a protocol error, as other invalid frames do; nothing is truncated. A replaced session's `About` is ignored.
- **The version is 1 to 64 bytes of `[0-9A-Za-z.+-]`.** That is semver's alphabet, and 64 is the most `LODESTAR_BUILD_VERSION` holds (`build.rs` caps it there), so a nightly's version fits. The step 0 plan said 32; 64 is the build's own limit, and the alphabet still rules out markup, controls and a second line. It is the worker's own word, shown to the admin and never used for a decision.
- **A worker of minor 1 and one of minor 2 both join a minor-2 coordinator (runner's test).** The older one shows no version. A session that reports none clears the version the last session reported, so a downgraded worker doesn't show a stale one. The version is kept while the worker is offline.
- **Workers report `LODESTAR_BUILD_VERSION`** through the worker runtime's default session settings (`Settings::default()`). A session built on a bare `WorkerConfig::default()` has no version and sends no `About`.

## Connected since

- **`connected_since` is the coordinator's clock when the current session started (runner),** in Unix seconds, and null while the worker isn't connected. Never the worker's clock.

## Display name

- **Its own row, `workers.label.<id>`, plain text (runner).** The prefs row (`workers.prefs.<id>`) is JSON v1 with `deny_unknown_fields`: a new field there would make an older build read the row as unreadable after a downgrade, and an unreadable row reads as paused. A separate row leaves the prefs format alone.
- **Set through `PATCH /workers/{id}` `display_name`.** `null` or `""` (or only spaces) removes it, and leaving the field out keeps it. `name` (the certificate's) and `id` stay read-only: a `PATCH` naming them is refused as `bad_body`.
- **Validation (runner):** trimmed, then 1 to 64 characters, one line, and no character `lodestar_metainfo::hidden_char` removes (controls, Cf, line and paragraph separators, tags). A name that fails is 422 `invalid_value` on `display_name`, before the binary sees it. A row that fails the same check on start (edited by hand) is left alone and not shown.
- **Written in the same transaction as the prefs row,** and deleted with it on revoke and purge (runner).

## WK-13b follow-ups (#1243's review)

- **A re-verification start can't outlive `close`.** The start checks, under the state lock, that the server it was started for is still the current one, and `close` stops the checks again after clearing the current server. A failed check's restart goes through the same path.
- **Re-verification starts only once the server is current,** so a server registered by `open` is never left without checks (it failed closed before: no checks, so no quarantine). If `open` and the verdicts' registration both see the server, both start the checks and the second replaces the first. A test closes the port and opens it again: the checks stop with it and start again on the new server.
- **A test that a stop during a re-fetch ends it.**
