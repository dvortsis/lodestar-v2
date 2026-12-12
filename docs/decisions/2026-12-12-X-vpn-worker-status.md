# X-vpn-worker-status decisions

Follow-up to X-vpn-bind-worker (`2026-12-11-X-vpn-bind-worker.md`, #1407), which left "telling the coordinator" as an accepted gap. A worker whose crawl interface (its VPN) is down pauses but stays connected; the coordinator now knows why, and Settings → Workers says "VPN down". The pause itself and the guard are unchanged.

## Step 0
- **Where the state lives:** the worker's guard (`runtime::Config::vpn`, `lodestar_network_policy::iface::Guard`). `Shared::vpn_down` (the guard not up, `bind_failed` included) is what pauses the pool and the claims, so it is also what's reported.
- **Not a `Heartbeat` field (the brief's default proposal), a new message.** Frames are postcard, which is positional, and `frame::decode` refuses trailing bytes (`FrameError::Trailing`): a field added to `Heartbeat` would make every older coordinator refuse a newer worker's heartbeats, and a newer coordinator refuse an older worker's. X-worker-facts met the same constraint for `About`. So `PROTOCOL_MINOR` goes to 3 and `ToCoordinator::CrawlInterface { down: bool }` is appended as the last variant (tag 12), so every older message keeps its tag (tested).
- **Compatibility, both ways, by the minor (as `About`):**
  - A worker sends it only to a coordinator whose `Welcome.minor` is at least `MINOR_CRAWL_INTERFACE` (3): `SessionHandle::crawl_interface` returns `Ok(false)` and sends nothing to an older one, which would stop the session over a message it doesn't know (tested).
  - A coordinator takes it only from a session whose `Hello` said minor 3 or later; from an older one it's a protocol error that stops the session, as `About` is (tested). An older worker never sends it, and its workers simply never show "VPN down".
  - No bound is loosened: the message is a tag and one byte that must decode as a bool; any other byte, a missing or extra byte, or an unknown tag is refused (`a_crawl_interface_message_decodes_only_as_a_bool`).
- **The workers API today** returns `status` (online, draining, paused, offline, quarantined) and `clock_skewed`, shown by `StatusLabel` as icon + text with "Clock off" beside the status. "VPN down" goes the same way: a second icon + text beside the status, not a new `status` value. The worker is still online (connected, holding its leases), and a new enum value would change `WorkerStatus` for every client.

## The coordinator
- **Kept on the session (`SessionSlot::crawl_down`), not on the worker.** A session starts as up, and the word goes with its session, so a disconnect or a replacement clears it without a separate reset. `WorkerStatus::vpn_down` is false while the worker isn't connected.
- **Taken as often as it changes,** unlike `About` (once per session): it's a state, each message sets it. A replaced session's word is ignored, as its other messages are.
- **Its own word, never trusted:** it's shown to the operator and decides nothing. Leases, grants and placement don't read it (the worker already claims nothing while down).

## The worker
- **`report_vpn` in `worker/runtime.rs`,** one task beside `follow_vpn`, only when a crawl interface is set. It watches the guard and the current session. A new session is told only while the interface is down (the coordinator starts it as up), then on each change; a send that didn't go through is tried again on the next change, the next session, or within `stats_every`. The pause, the claims and the DHT driver are untouched.

## The API and the screen
- **`GET /workers` `vpn_down: bool`** (required), false while offline and for workers older than minor 3. No count was added to `WorkerList`: nothing asked for one.
- **Settings → Workers:** "VPN down" (zh "VPN 已断开", `docs/ui-glossary.md` `vpn_down`) beside the status, with the pause-circle icon and the info ink the status pill uses for the main process's VPN down, never colour alone. Not shown while the worker is offline. The drawer adds one line after the status: the worker stopped crawling to keep its traffic on its VPN and resumes when the VPN is back (worded per the glossary: not an error). Shown with the status lines' chain, so a quarantined worker's line wins.
- **The list order is unchanged:** VPN down isn't an error (glossary), and the brief didn't ask for a new rank.
- **Sizes (`npm run size:ci`):** Settings WorkersScreen (first view) 32.36 → 32.43 kB (limit 45 kB); Workers drawer and dialogs (on demand) 45.31 → 45.45 kB (limit 45.46 kB). No limit raised; the drawer chunk is now within 10 B of its limit, so its next change needs a raise.

## Tests
- `crates/cluster/src/proto.rs`: `older_messages_keep_their_tags` (tag 12), `a_crawl_interface_message_decodes_only_as_a_bool` (hostile bytes).
- `crates/cluster/src/tests.rs`: `a_worker_s_crawl_interface_shows_while_its_session_lasts`, `an_older_coordinator_gets_no_crawl_interface`, `a_crawl_interface_from_an_older_worker_is_refused`.
- `crates/lodestar/src/worker/runtime.rs`: `the_coordinator_is_told_when_the_interface_goes_and_comes_back` (Linux and Windows, as the guard switch it uses).
- `crates/lodestar/src/cluster/ops.rs`: `a_worker_s_vpn_down_shows_while_it_is_connected` (a real coordinator and worker over TLS).
- `crates/api/tests/workers.rs`: `the_list_says_which_workers_have_their_vpn_down`.
- `web/src/lib/features/workers/WorkersScreen.test.ts`: the list's "VPN down" (icon and text, not for an offline worker) and the drawer's line.
- Every wait is a condition with a deadline of at least 10 s.
