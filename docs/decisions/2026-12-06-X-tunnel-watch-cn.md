# X-tunnel-watch-cn decisions

Round 1 (queue item 63) held at the day's step 12 on 2026-12-06Z. `tunnel-watch.py check` failed for one arm three times, and passed for the other two only by chance. PIA's v6 server list (`SERVERLIST_URL`) returns a varying subset of its servers: each arm's endpoint appeared in 1–2 of 6 fetches taken 10 s apart, and at one point in none. The watcher looked the server's certificate name up once per start, so `check`, `drill` and every start of `watch` could fail on a healthy arm. The owner allowed this one fix session for a round-1 bug (2026-12-06Z). The runner approved the step-0 plan on 2026-12-06Z, with the condition on event readers below. Calls not marked as the runner's are this PR's, and the runner flags them to the owner (`docs/owner-decisions.md` §2.19). It supersedes nothing in `2026-12-04-X-cr-round1-tunnel.md`; it adds to how the watcher finds the name.

## The lookup retries within a bound
- **Up to 12 fetches, 10 s apart, and no new fetch starts past 120 s** (`CN_LOOKUP_TRIES`, `CN_LOOKUP_GAP_S`, `CN_LOOKUP_BOUND_S`; the brief's numbers, the runner's approval). It stops at the first fetch that lists the address.
  - Each fetch is still one request with the existing 10 s per-operation timeout (`HTTP_TIMEOUT_S`). The worst case is about 2 min plus one fetch.
  - When no fetch lists the address, the failure is today's: exit 3 and the same message.
- **The loop is in `Watcher.lookup_cn`, not in `PIA.server_name`** (runner, step 0). It needs the host's clock, so the tests use the fake clock with no sleeps. It also needs the stop flag, so a SIGTERM during a `watch` start still ends the watch within a read. `PIA.server_name` stays one fetch.
- **How this combines with `watch`'s own start retries.** A failed lookup is still a transient, remote start problem. `watch` then waits 10 s, then 20 s, doubling up to 300 s (`PREFLIGHT_BACKOFF_MAX_S`), and tries the whole start again, with a whole lookup each time. So a server PIA's list never shows costs up to 12 fetches about every 2 min plus the wait. The PIA token is only asked for after the lookup passes, so the shared login is posted no more often than before.

## The name is kept beside the stack's secrets
- **`<stack>/secrets/.tunnel-watch-cn`, written after a successful list lookup:** one JSON line, `{"cn": …, "tie": …, "v": 1}`. Like `wg0.conf`, it's written to a temporary file, synced, renamed into place and the folder synced, with mode 0600 and root ownership. A failed write isn't fatal: the next start looks the name up again.
- **The tie is an HMAC-SHA256** over a fixed tag, the wg0.conf endpoint address and the name. Its key is the stack's control-server key in `gluetun-auth.toml`, which is root-only and never replaced while a stack lives.
  - No address is written in clear. Without the key, the file can't be matched against PIA's public list of addresses. A plain or salted hash of an IPv4 address could be (2³² candidates).
  - The tie covers the endpoint only, not the whole `wg0.conf`. The watcher rewrites `wg0.conf` after each restore that changes the key, address or port on the same server, and that must keep the name. A `wg0.conf` for another server (a new endpoint) doesn't match, so its name is looked up again.
  - Including the name in the tie means an edited name doesn't match either.
- **`check` now writes the kept file too.** It's the only change `check` makes, and it's the point: the `drill` that follows uses the name `check` found. Its output line still says "server listed" (the brief keeps `check`'s output as it was), though the name may now come from the kept file, which a list lookup filled.
- **Reading it is strict, and anything off means a fresh lookup, never a crash.** The file must pass `read_private` (a regular file, not a link, root-owned when run as root, no group or other access), be at most 1 KiB, be UTF-8 JSON with exactly `v` = 1, a valid hostname `cn` and a 64-hex `tie`, and match the tie (a constant-time compare). A link is replaced, never followed.
- **A kept name gets no more trust than a listed one.** addKey still pins PIA's CA and the name (`pinned_context`, `cert_names_match`), so a wrong or stale name can only make a registration fail, never succeed against another server. The token goes out only after the certificate check passes.
  - An attempt that fails the name check deletes the file if it still holds that name, whether it was kept or just listed, so the next `check`, `drill` or `watch` start looks the name up again.
  - A running `watch` doesn't look the name up in the middle of a restore (runner, step 0). It keeps failing closed until it starts again.
  - Tests: `KeptNameTest.test_a_kept_name_that_fails_the_certificate_check_fails_closed` (simulated), and `LiveTest.test_a_kept_name_failing_pias_certificate_fails_closed_over_tls`. The second runs against the local TLS server signed by the test CA: no `/addKey` request reaches it.

## The events file (the runner's condition)
- **The `start` record of `drill` and `watch` gains four fields:**
  - `cn_source`: `kept` or `list`;
  - `cn_fetches`: 0 when kept;
  - `cn_lookup_s`;
  - `cn_kept_ignored`: why a kept file wasn't used (`tie`, `form`, `mode`, `size` or `file`), or null.

  These are counts and words only, never an address or a name. When a `watch` start looks the name up but then fails a later step (the token or gluetun's control server) and tries again, the record keeps that lookup's fields rather than "kept, 0 fetches". No kind or field is removed, and the exit codes, command lines and `check`'s output are unchanged.
- **Every reader was checked first.** Nothing parses `tunnel-events-<arm>.jsonl` field by field:
  - `infra/fleet/steps/vm/round1-coordinator.py` only hashes it into the archive (`tunnel_events_sha256`) and references it in the manifest;
  - the collector, `analyze_cr.py` and `docs/soak/tools/linux/*` don't read it;
  - the runner reads it by hand.

  So the new fields on the existing kind change how no day is judged, and no reader needed a test.
