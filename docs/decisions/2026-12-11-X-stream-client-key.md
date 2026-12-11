# X-stream-client-key decisions

The event stream (`GET /events`) and the live log (`GET /logs/stream`) count their per-client caps by the API's one client key, as runner records r29 says (the runner's call). Before this, each stream had its own key.

## What changed
- **One key.** Both streams now take the client from `search::LeaseClient`, the key the search lease cap already counts by (X-sec-S8-18, #1214; r29's flag 1). In order, a client is:
  - the session a verified cookie names;
  - an API key or feed token (neither can open these streams, so this case doesn't arise here);
  - the user a trusted proxy signs in;
  - otherwise, the client's address (the forwarded one behind a trusted proxy).
- **What the key counts:**
  - `/events`: its per-client cap, 4 streams, past which the client's oldest stream is replaced (X-crfix-api-insights).
  - `/logs/stream`: its per-client cap, 2 streams, past which a `429 too_many_streams`.
  - The live-query registry (`POST /search/live`, `DELETE /search/live/{id}`). It goes through `events::session_of`, which now returns the same key. The registry has to use the key `/events` uses, because each stream delivers its own client's live counts.
- **The streams' own key functions are gone.** Each hashed the session cookie, or else the trusted proxy's user together with the client address.
- **The caps' sizes don't change.** Neither does the global cap, the replace rule or the session re-check at each heartbeat.

## What a user can notice
- **Signed in with a password:** nothing. A session's cookie and its nonce name the same sign-in, so the old key and the new one group streams the same way.
- **Signed in through a trusted proxy (SSO):** a user is now one client on every device, not one per device address. This matches r29's flag 1 for the search lease.
  - **`/events`:** a user's open windows on all their devices share 4 streams. A fifth visible window anywhere replaces that user's oldest stream. That window shows `offline` and reconnects after 15–30 s, as the X-crfix-api-insights record describes for five windows in one browser. Hidden tabs close their streams after 10 s (the same record), so this needs five or more visible windows across the user's devices.
  - **`/logs/stream`:** an admin can have 2 live logs open across all devices, not 2 per device. A third answers `429 too_many_streams`.
  - **Live queries:** up to 4 per user across devices, not 4 per device. A fifth replaces that user's oldest. A device's event stream now also carries the live counts of the user's other devices. The web client already gets this from other tabs of the same browser, and it reads only the ids it registered.
  - Two different users behind the same proxy, or at the same address, are still separate clients.
- **No identity:** unchanged. Both streams are session routes, so a request with no verified session and no trusted proxy user gets the same `401 login_required` as every other session route, and holds no slot. A made-up cookie names no session, so it can't open a key of its own.
- **The OpenAPI text is unchanged.** It still says "a session" holds up to 4 streams. For a trusted proxy's user, a session now means the user on every device. The wording is left alone because changing it would also regenerate `web/src/lib/api/openapi.json`, which this slice doesn't own.

## Tests
Each test marked "fails on main" was run against `main`'s code with the new tests in place and failed.
- **`events` unit tests (`tests::client_key`):**
  - `session_of_is_the_api_client_key_for_any_request`: a property test. For any mix of valid and made-up cookies, proxy user headers and forwarded addresses, from the proxy or a browser, `session_of` equals `lease_client` with no access and with `Access::Session`. Fails on main.
  - `a_proxy_user_is_one_client_from_every_address`: one user from two forwarded addresses is one key; another user is another key; a made-up cookie beside the header is still that user; a verified session is its own key from any address; with no identity, the key is the forwarded address. Fails on main.
- **`tests/events.rs`:**
  - `a_proxy_user_on_two_devices_shares_one_cap`: one user's third device replaces that user's oldest stream (`: replaced`) instead of taking the hub's last slot; another user from the same address opens a stream of their own. Fails on main.
  - `without_an_identity_it_is_refused_as_every_route_is`: no cookie, a made-up cookie, or a forwarded address alone each get the same 401 as `/parse`, and no slot is held. This guards unchanged behaviour, so it passes on main too.
- **`tests/logs.rs`:**
  - `a_proxy_user_on_two_devices_shares_the_cap`: one user's third device gets a 429 with `Retry-After: 5` though the server has room; another user from the same address gets a stream. Fails on main.
  - `without_an_identity_the_stream_is_refused_as_every_route_is`: the same 401 as `GET /logs`, and no slot is held. This passes on main too.
- The existing cap tests pass unchanged: `past_all_streams_429_and_a_session_replaces_its_oldest`, `made_up_cookies_beside_a_proxy_user_share_one_cap` and `the_caps_are_per_session_and_in_all`.
