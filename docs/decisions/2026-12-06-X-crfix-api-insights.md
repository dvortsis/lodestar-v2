# X-crfix-api-insights decisions

Fixes for APIFEAT-03, APIFEAT-04 and APIFEAT-06 from the 2026-11-13 code review. The runner made the scope calls at step 0 (2026-12-05Z).

## APIFEAT-03: Serve reads #48's search counters
- **The gap:** every search adds to `SEARCHES` (by outcome) and `SEARCH_LATENCY` (by log bucket), but nothing in the API read them. So `GET /insights/serve`, the overview's `serve` and `stages.serve`, their `previous` twins, the `insights` event and the digest's overview were all null.
- **One reader (`stages::searches`)** feeds:
  - the Serve page, now and previous;
  - the overview's `serve` and `stages.serve`, now and previous (`stages::overview_serve`).

  It uses the same two-grain read as the other stage pages: compacted days, sealed days from the cache (both metrics are warmed with the rest) and hours. The `insights` event, the digest and `export.csv` get the values through the overview and the page.
- **Definitions** (runner):
  - `searches` counts every search answered, failed ones included (keys 0, 1 and 2). It's 0, not null, when there were none.
  - `zero_result_rate` = key 1 ÷ (keys 0 + 1): a failed search has no total, so it's left out. It's null when none answered.
- **Latency percentiles** use metric 9's buckets: bucket `b` covers `[2^(b-1), 2^b)` ms.
  - The rank is ⌈p % of n⌉. Its value is the geometric midpoint of the bucket that holds it. Two buckets have no midpoint: bucket 0 (under 1 ms) reads 0.5 ms, and the open bucket 16 reads its lower bound, 32,768 ms.
  - Values are rounded to 0.1 ms. The buckets are a factor of 2 wide, so the values are always ≈, as `docs/metrics.md` §6.7 already said.
- **Too few searches** (runner):
  - p50 needs at least 1 search.
  - p95 needs at least 20. Below that, ⌈0.95 n⌉ = n, so it would just be the slowest search.
- **Trend gaps:** the existing gap rule. A bucket with search rows shows them. Without any, it's 0 where the crawler measured the hour and null where it didn't. A paused hour reads as a gap even though searches were possible then, as on every other stage page.
- **Known limit:** there's no "searches counted since" mark. Hours before #48's counters existed read as 0 searches where the crawler measured them, not null. Adding a mark needs a store change, which isn't worth it for history that old.
- **Still null:** `cancel_rate`, `facet_sampling_rate`, `alerts_fired`, `sends`, `notifications_*`, `top_queries` and `top_zero_result_queries`. Their counters don't exist yet.
- **No Serve line in the digest** (runner): `docs/metrics.md` §7.8's line table has none.
- `docs/metrics.md` §6.7, §7.5 and §7.7 and the DTO docs (so `openapi.json`) now say this.

## APIFEAT-04: the digest's scheduler moves to X-notify-dispatch (option B)
- **Nothing here sends the digest.** All four Settings labels stay "(not active yet)": digest, digest day, digest hour and digest channels (X-crfix-integrations).
- **Why (runner, option B over A):**
  - "Once per period across restarts" needs durable state. X-notify-dispatch already adds a dedup table that survives a restart. Building the scheduler here would add a second mechanism (a new table and migration, or an ad hoc file) that the dispatcher would then replace.
  - Three of the four digest channels (email, ntfy, Discord) can't send until the dispatcher's per-channel send exists. The fourth, RSS, would need a new feed route and token here, which the dispatcher would redo.
- This supersedes X-crfix-integrations' "the digest's schedule and sending stay with X-crfix-api-insights". The runner records the scope move in X-notify-dispatch's entry.

## APIFEAT-06: event-stream slots can't be held by dead clients
- **A runner refinement of the §16 caps entry, flagged to the owner (§2.19).** §16 (B4) says that past either cap (64 streams in all, 4 per session) the answer is `429 too_many_streams`.
  - **Past the session's cap, the session's oldest stream is now closed and the new one admitted.** The counts don't move.
  - Past the global cap, the answer is still the 429, with `Retry-After: 5`. A full session still replaces its own oldest even when the hub is full, because the total doesn't grow.
  - Why: a client that vanishes without a FIN or RST holds its slot until the kernel gives up on the socket, about 15 minutes. Four such streams locked their session out of live updates for that long, and every reconnecting tab got "close a tab" 429s. Live queries already handle their own cap this way.
- **What a replaced stream's client sees:** its last frame is `retry: 30000` with the comment `: replaced`, then the stream ends. There's no new event type. The frame goes out only if the client's queue has room, so a client that has stopped reading gets nothing.
  - The web client (`events.svelte.ts`) treats it like any clean close. It shows `offline`, then reconnects with `Last-Event-ID`, and the ring replays what it missed.
  - The client takes the `retry:` value as its backoff base, so it waits 15–30 s (jittered) before reconnecting, not 2.5–5 s. The next stream's own `retry: 5000` resets the base.
  - **With more streams than the cap on one session, the churn never stops.** That means five or more visible tabs, or five or more devices under one proxy user at one address. Each reconnect replaces the next-oldest stream, so each extra tab costs one replacement every 15–30 s, and the replaced tab shows `offline` until it gets back in.
    - Hidden tabs close their streams after 10 s, so this needs five or more visible windows.
    - **For a later web brief:** treat `: replaced` like a 429, showing `busy` with the slow retry rather than `offline`. The runner has been told.
  - Sessions are per cookie, or per proxy user and client address, so a session only ever replaces its own streams.
- **The client's task holds the slot, not the response body.** Once the server can't write to a socket, it stops polling that response's body, so a slot held by the body lasted as long as the socket did. The task releases it when:
  - the client goes away;
  - the stream is replaced;
  - the hub closes;
  - the session ends;
  - a send times out.

  Release now happens a scheduler tick after the body drops, not during the drop.
- **A send deadline,** `EventsConfig::send_timeout`, 30 s (two heartbeats). A frame that can't get room in the client's queue for that long ends the stream. That covers a client that stays connected but stops reading. It also means the session re-check at each heartbeat can't be held off by a parked send.
- **TCP options on the API listener's accepted sockets** (`services::tune_api_socket`, through axum's `ListenerExt::tap_io`). No other listener gets them.
  - `SO_KEEPALIVE`: first probe after 60 s idle, then every 15 s.
  - On Linux, `TCP_USER_TIMEOUT` of 120 s. Keepalive alone doesn't help while a heartbeat is waiting for its ACK, because the retransmission timer governs then. The user timeout caps that wait.
  - A healthy client ACKs each 15 s heartbeat, so it never comes near either limit.
  - **Trade-off, on every API response, not just event streams.** On Linux 5.11 and later, the user timeout also cuts a peer that keeps its receive window shut for over 120 s, even though it answers probes. So a download whose reader pauses for over 2 minutes is cut and has to be restarted: for example a paused browser download of a search export, a settings backup or a logs download.
    - The options are set when the connection is accepted, before the route is known, so they can't be scoped to `/events` alone.
    - The runner has been told.
  - On Windows and macOS, keepalive covers idle sockets. A dead event stream there is covered by per-session replacement, not the send deadline: its heartbeats (about 24 B every 15 s) never fill the kernel's send buffer, so a send never waits. Its slot counts against the global cap until the OS gives up retransmitting.
  - Setting the options is best effort: a socket that refuses one keeps the system's value.
- **Dependency:** `socket2 =0.6.5` with `all` in `crates/lodestar` (runner grant). It was already in the lockfile, and `network-policy` already enables `all`. The lockfile changes by one dependency line. `cargo deny check advisories` passes, and its bans, licenses and sources findings are the same as on `main`.

## Tests
Every new test below fails on `main`'s code: either it asserts what `main` didn't do (Serve's nulls, the 429 at a session's cap, keepalive off), or it calls what `main` didn't have. The send-deadline test was also mutation-checked, as noted. Two existing tests were only adjusted; they're marked.
- **`insights::stages` unit tests:**
  - `latency_buckets_read_as_their_midpoints`;
  - `latency_percentiles_take_the_bucket_holding_the_rank`;
  - `p95_needs_twenty_searches`;
  - `failed_searches_count_but_have_no_zero_result_rate`.
- **`tests/insights.rs`:**
  - `serve_reads_the_search_counters`: the page, previous, the overview and its previous, the gap rule, day buckets;
  - adjusted, not new: the assertions in `goldens`, `stage_goldens` and `insights_events_go_out_only_while_someone_listens` that expected Serve's nulls;
  - the story now has latency rows beside its 77 searches;
  - `tests/insights_workers.rs`, `sealed_cached_and_compacted_days_read_alike`: Serve on its page and the overview read the same live, from the sealed-day cache and from compacted days;
  - goldens: the overview's 24h, 30d and 7d-compare, Serve 24h, and the Serve trend CSV.
- **`services::search_counter_tests`:** the API's metric codes and bucket scheme match what `searched` writes.
- **`events` unit tests:**
  - `caps_replace_a_sessions_oldest_and_refuse_past_all`, including the live-query registry closing once every slot has dropped, replaced ones included;
  - `a_replaced_stream_ends_and_its_successor_carries_on`, including the `retry: 30000` / `: replaced` last frame;
  - `a_stream_that_is_not_read_ends_after_the_send_timeout`: paused clock. It fails both without the timeout and with the slot back in the body.
- **`tests/events.rs`:**
  - `past_all_streams_429_and_a_session_replaces_its_oldest`, replacing `caps_answer_429_and_free_on_disconnect`;
  - `made_up_cookies_beside_a_proxy_user_share_one_cap`, now by replacement;
  - adjusted, not new: `a_thousand_connects_and_disconnects_leave_the_count_at_zero` now waits for the release with a 15 s deadline, because the client's task releases the slot a tick after the body drops.
- **`services::socket_tests::accepted_sockets_get_keepalive_and_a_user_timeout`** reads the options back. That's the only test of the socket options, and enough: what they do (probe an idle peer, drop one that leaves data unacknowledged) is the kernel's job. Kernel timers don't follow tokio's paused clock, and loopback ACKs everything at once, so a test that a healthy stream outlives the timeout couldn't fail.
