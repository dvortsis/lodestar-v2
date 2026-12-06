# X-tunnel-watch-cn: the tunnel watcher finds its arm's server name reliably

- **Kind:** core tooling (untrusted input and a pinned TLS name), Opus session. **Branch:** `slice/X-tunnel-watch-cn` from fresh `origin/main`. **PR title:** `X-tunnel-watch-cn: The tunnel watcher finds its arm's server name reliably`.
- **Why now:** round 1 (queue item 63) held at the day's step 12 on 2026-12-06. `tunnel-watch.py check` failed for one arm three times, and passed for the other two only by chance. PIA's v6 server list (`SERVERLIST_URL`) returns a varying subset: each arm's endpoint appeared in 1–2 of 6 fetches taken 10 s apart, and in none of them at one point. Building is paused (the owner, 2026-12-06), and this is the one fix session the owner allowed for a round-1 bug.
- **Owns:** `infra/pia-bridge/vm/tunnel-watch.py`, `infra/pia-bridge/tests/test_tunnel_watch.py`, `infra/pia-bridge/README.md` (the watcher's section only), `docs/soak/runsheets/host-round1-runsheet.md` (only the step-2 lines about `check` and `drill`, if they change), `docs/decisions/*-X-tunnel-watch-cn.md`. Anything else needs a step-0 grant.

## The work
1. **Read the code first.** `Watcher.preflight` calls `PiaWeb.server_name(conf["ip"])` once, and `self.cn` is reused for every `addkey` while the process lives. A `check`, a `drill`, and every (re)start of `watch` look the name up again.
2. **Make the lookup reliable,** without weakening anything:
   - (a) `server_name` retries the list itself before it gives up, bounded: about 12 fetches over at most about 2 min, stopping at the first that lists the address. Keep one fetch per attempt, a timeout per fetch, and a fixed total bound. `check` and `drill` must still end in a few minutes at worst.
   - (b) Keep the name from a successful lookup in the arm's stack folder: one small file beside the stack's other secrets, mode 600, written atomically, holding the certificate name and something tying it to that wg0.conf's endpoint. **Never write an address in clear;** a keyed or salted hash of the endpoint is fine, or tie it to the wg0.conf's own hash. A later preflight uses the kept name when it matches the current wg0.conf, and only looks the list up when there's no match. A fresh wg0.conf (a new server) therefore looks it up again.
   - (c) The kept name is still checked as now: `addkey` pins PIA's CA and that name. A wrong or stale name can only make a registration fail, never succeed against another server. Say so in the decisions file, and test that a kept name that doesn't match the server's certificate fails closed.
   - (d) Validate the kept file like any other input: its size, its mode (refuse group or other access, as `read_private` does), a valid hostname, and the endpoint tie. Anything off means a fresh lookup, never a crash.
3. **The events file** records a lookup that needed retries, or used the kept name, as a field or kind. Times and counts only, never an address or a name.
4. **Tests,** with no fixed sleeps (the fake clock):
   - a list that lists the address only on the k-th fetch;
   - a list that never does, which gives the same failure as today within the bound;
   - the kept name reused across `check`, then `drill`, then `watch`;
   - a new wg0.conf ignoring the kept name;
   - a tampered, oversized, wrong-mode or wrong-endpoint kept file causing a fresh lookup;
   - a kept name that fails the certificate check failing closed.
   - Each fails without its change.
5. **Docs:** the watcher's README section, and the run sheet's step 2 only if the operator's steps change. They shouldn't: `check` simply passes more reliably.

## Rules
- **Round 1 may be running on lodestar-host when you finish.** Change nothing about what a running day reads or writes: no event kinds removed, the same exit codes, the same command lines.
- The runner tells the owner when to use the new commit.
- No threshold or number set by the owner or the spec changes.
- No fixed sleeps in tests.
- python3 -I for scripts. Run `infra/fleet/run_tests.sh`, or the pia-bridge suite at least; say which suites this container can't run.
- **Step 0:** message the runner your plan (the retry bound, the kept file's name, format and tie, the event field) and the owns. Wait for `go`.
- Self-review per `.claude/skills/steward/SKILL.md`, then message the runner `ready` with the head sha.
- Building is paused: after this PR merges, the session is archived.
