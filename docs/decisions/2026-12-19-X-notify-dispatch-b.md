# X-notify-dispatch-b decisions

Part 2 of X-notify-dispatch: webhooks are routed, signed, and health notifications are sent. It extends [part 1's decisions](2026-12-18-X-notify-dispatch.md). The runner's step-0 ruling (2026-12-19) set the design below, and moved the digest to part 3 (`X-notify-dispatch-c`), whose design it pre-approved.

## Webhook signatures
- **Format:** `X-Lodestar-Timestamp: <Unix seconds>` and `X-Lodestar-Signature: v1=<hex>`, the HMAC-SHA256 of `"<timestamp>.<raw body>"`. The key is the secret's text as UTF-8, prefix included, so a receiver needs no decoding. `v1=` leaves room for another scheme.
- **The receiver's check:**
  - the timestamp within **300 s** of its clock, either way;
  - then the signature, compared in constant time;
  - then a notification already seen inside the window is dropped, by the body's `id` (it's the same on every retry and re-send).

  **Replay (runner, 2026-12-19):** the signature covers the body, not the `X-Lodestar-Delivery` header. So a receiver deduplicates on the body's signed `id`, and refuses a request whose header differs from it. Otherwise a captured request replayed inside the window with a fresh header would pass. The scheme stays v1, and the README's example does this.

  `crates/integrations/README.md` has Python and openssl examples, and a test holds both to the same value as the Rust signer.
- **Each attempt signs again** with its own timestamp, so a retry is never stale. A test checks that each retry verifies with its own.
- **A redirect to another origin drops the `X-Lodestar-*` headers** (the guarded client's rule), so the receiver there refuses the request.

## The signing secret
- **Made by the server, never typed in.** It's 32 bytes from the OS's random source, shown as `lsw_` and 64 hex digits.
  - `POST /settings/notifications/webhook-secret` makes it and answers it **once**, with `Cache-Control: no-store`.
    - A second call needs `replace: true`, or it answers 409 `secret_set`.
    - Before a webhook address is saved it answers 409 `webhook_url_unset`, because a secret made for no address would be cleared by the save that sets one.
    - Both checks run under the settings write lock, so two requests, or a save beside one, can't slip between.
  - It's saved sealed, like every settings secret. The copies made on the way in (the generated text, the response body) aren't zeroized, as with the other settings secrets (runner: not needed).
- **The trusted path** (`Registry::generate_secret`, runner grant):
  - It sets only the fields on an explicit allowlist (`GENERATED_SECRETS`), which holds just `notifications.webhook_secret`. The value is made inside it, and the caller gives none.
  - PATCH, batch PATCH, preview and import refuse to set the field: it's read-only to them. A reset to `null` is allowed (`lodestar settings reset`, Reset in the app), because clearing it is always safe.
  - Tests cover each, and a field off the allowlist.
- **Never shown again:** not by GET (only "set"), the index, the export (with or without preferences), logs, metrics or any `Debug` (the response DTO's included). Tests cover each of these. The diagnostics block lists only changed settings' names, built from the same redacted section values GET returns; it has no test of its own.
- **Bound to the receiver** (`SECRET_ENDPOINTS`, as `ntfy_token` is to its server):
  - A new webhook URL clears it, so the user makes a new one for the new receiver.
  - Send test signs only when the URL on screen is the saved one: a signed request sent elsewhere could be replayed to the real receiver inside the window.
- **Regenerate replaces it at once**, with no overlap in 1.0. Requests signed with the old one stop verifying, and the screen says so before it replaces.
- **One settings snapshot per send:** the route check and the sender are built from the same snapshot, and the real sender is never built for a webhook without a secret. So a save between the two (a new address clears the secret) can't send unsigned (tested).
- **No secret, no route:** notifications go to a webhook only once it has a secret. Until then the webhook box on each route is off and says why, while Send test still sends, unsigned.

## Health notifications
- **The rule is Insights' own.** `api::insights::health_now` (runner grant) reads the overview's conditions, with the same `stale_of` and threshold:
  - `writer_stalled` means no writer flush for over 120 s while running;
  - `index_lag` means the index more than 30 s behind;
  - `paused` never notifies, because the user chose it.

  Each condition is read on its own. The overview shows only the first that holds, so a stalled writer would otherwise mask the index lag and send a false "caught up".
- **Read on its own 60 s tick** in the dispatcher's claim loop, through the ops snapshot. Nothing is added on the writer or index path.
  - A read is bounded to 10 s and then counts as no reading, so a store that a stalled writer holds never holds up the alert and update claims (tested with a read that never answers).
  - A note the store refuses is claimed again on the next tick, and the keys make that idempotent, so a full disk doesn't lose "stopped saving" for the gap (tested).
- **Damped:**
  - A reason counts as entered after **2 readings in a row**, and as recovered after **5 minutes clear**.
  - An entry is sent at most once per reason per **30 minutes**. One that starts inside that gap is sent once the gap has passed, if it still holds; one that clears first isn't sent, and neither is its recovery.
  - Paused, or no reading, changes nothing. A paused reading restarts the counts, and for 3 minutes after it, or after a start, a writer that hasn't flushed yet isn't a stall.

  Tests cover a transition, flapping, the gap, a long outage inside the gap, pausing and resuming, and both conditions at once.
- **Keys:** `health:<reason>:<entered unix>` and `…:recovered`, through `notify_deliveries`, on `route_health`. A recovery is claimed only on a channel where its outage was, so a route added in between never gets "saving again" with nothing before it (tested).
- **The damping state is in memory.** A restart during a stall can send it again once it's seen for 2 readings. That's accepted, and nothing outside the process records it.

## Labels and the UI
- "(not active yet)" comes off health routing. The route helps say a webhook needs a signing secret.
- **The settings engine's narrow exception** (`form/widgets.ts`): a secret always gets the secret control, except one that's both write-only and read-only, which only the server sets. That one may take a registered widget. The "Read only" status isn't shown for it.
- **The widget** shows the new secret once, with Copy, and asks inline before replacing it. Generate waits for a saved, unchanged address. A secret the server cleared stops showing. Before a new webhook address is saved, it says the save will clear the secret (runner condition). It loads on demand.

## Size (runner, §2.26, 2026-12-19)
Measured with `npm run size:ci -- --json`, at the measured values with no headroom. The widget loads on demand. It confirms a replacement inline, not with a dialog, to keep it small.
- `Settings connection screens (on demand)`: 16.23 KB → 18,438 B. That's the widget's own chunk, plus the warning (the runner's condition) that a new address clears the secret and the review's fixes (waiting for a saved address, dropping a secret the server cleared). The granted 18,100 B was measured before these.
- `Settings connection messages (on demand)`: 4.51 KB → 4,583 B, for the secret's label and help, and the route help.
- The first views, for the engine's exception:
  - Notifications: 46.51 KB → 46,548 B;
  - Integrations: 45.4 KB → 45,449 B;
  - Insights: 46.24 KB → 46,252 B.

## Files outside the brief (runner grants, 2026-12-19)
- `crates/lodestar/src/settings/mod.rs`: the trusted generate path and its allowlist.
- `crates/api/src/settings.rs`: the `SettingsApi` method, the route and its handler.
- `crates/api/src/insights.rs`: `health_now` and its `HealthNow`.
- `crates/lodestar/src/services.rs`: wiring.
- The regenerated `openapi.json` and `schema.d.ts`.
- Tests and goldens:
  - `crates/lodestar/src/settings/api_tests.rs`;
  - `crates/lodestar/src/settings/golden/settings_{index,notifications}.txt` (re-blessed for the new field);
  - one line each in `crates/lodestar/src/cli/settings.rs` and `crates/api/tests/openapi.rs`.
- `web/.size-limit.mjs`.
