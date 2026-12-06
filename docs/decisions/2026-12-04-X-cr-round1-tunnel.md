# X-cr-round1-tunnel decisions

Round 1 day 1 (2026-12-01, lodestar-host) lost two arms' tunnels mid-day. PIA's servers stopped accepting arm A's and arm B's WireGuard keys at 07:20:11Z and 18:18:26Z. Under CR-SPEC-R1 §8 class 1 that voided the day, and the round allows no stack restart mid-day. This slice adds a per-arm watcher that restores a lost peer in place, on the same server, with no container restart. The runner approved the step-0 plan on 2026-12-04 with the changes noted below. Calls not marked as the runner's or the owner's are this PR's, and the runner flags them to the owner (`docs/owner-decisions.md` §2.19).

## What PIA and gluetun do (step 0's findings)

- **gluetun reads `wg0.conf` once, when its container starts** (v3.41.3, `internal/configuration/sources/files/wireguard.go:14-26`). Each internal VPN restart reuses the settings in memory (`internal/vpn/run.go:22`) and deletes and rebuilds `wg0` (`internal/wireguard/run.go:162-181`). The restarts come about every 6 s with no backoff while its health check fails (`internal/vpn/tunnelup.go:125-131`). So a `wg set` or `ip addr` change from outside is wiped within seconds, and editing the file mid-day does nothing.
- **gluetun's control server can change the live peer.** `PUT /v1/vpn/settings` merges the fields it's sent into the settings in memory, validates them, and restarts only the VPN loop when something changed (`internal/server/vpn.go:104-131`, `internal/vpn/state/vpn.go:18-32`). The container and its network namespace stay up, so Lodestar keeps its sockets' namespace. When the endpoint port changes, gluetun deletes its old endpoint rule and appends the new one (`internal/firewall/vpn.go`). Our post-rules stay at positions 1 to 3.
- **Checked against gluetun's own code.** A Go test was built in a v3.41.3 checkout with gluetun's real settings reader (a round-1 `wg0.conf` and environment), its auth middleware and its handler. It found:
  - an empty auth file (the `/dev/null` default) keeps the default roles;
  - with the watcher's file, every route but `PUT /v1/vpn/settings` answers 401, including `GET /v1/vpn/settings`, which would show the private key;
  - `{}` answers "settings left unchanged" with no restart;
  - the swap body changes exactly the private key, address, endpoint port and server key, and nothing else;
  - the same body sent twice restarts nothing.

  A live run of gluetun wasn't possible here: no kernel WireGuard, Docker Hub's rate limit, and ghcr's blob host is denied.

- **PIA** (public sources):
  - Keys drop when a server reboots, and possibly after hours of inactivity. A PIA contributor says not to "base any automation on the idea that the keys will stay on the server for a long time" (`pia-foss/manual-connections` issues #13 and #57).
  - A second addKey with the same token on the same server may expire the first key (`thrnz/docker-wireguard-pia` README and issues #154 and #171).
  - No public source says the same key can be registered again, and the reply's `peer_ip` and `server_key` can change (thrnz `run`).
  - The token's "24 h" is only the manual-connections script's own `date --date='1 day'`. No public way refreshes a token without the password.

## The mechanism (`infra/pia-bridge/vm/tunnel-watch.py`)

- **One watcher per arm, run as root on the host.** Python standard library only, plus the host's `nsenter`, `ip`, `wg` and `docker`. It refuses to start, naming what's missing, without `wg` (wireguard-tools) or when the arm's `wg0` isn't kernel WireGuard (runner, Q4).
- **Detection (runner's numbers):**
  - It reads `wg0` every 2 s (`POLL_S`): `ip -d -o link show dev wg0` for the interface and its kind, then `wg show wg0 latest-handshakes` and `wg show wg0 transfer`. Neither prints a private key.
  - It triggers when nothing has been received for 10 s while bytes go out (`RX_STALL_S`). Lodestar's traffic never stops, so a dead peer shows within seconds.
  - A backstop triggers on a handshake 130 s old (`HANDSHAKE_BACKSTOP_S`), but only when nothing has been received for 10 s either. Received traffic proves the peer still holds the key, so a late rekey alone is no loss (self-review B1: without this, a held handshake re-triggered every read).
  - Both are tracked across gluetun's rebuilds of `wg0`: a new ifindex resets its counters, so any received byte on it counts as traffic back.
  - **When `docker inspect` fails** (a daemon hiccup), `wg0` is still read but nothing is restored. The watcher stops only after 15 s of failures (`GONE_AFTER_S`), or at once when the container's PID changes (`container_replaced`).
- **Restore, current key first (runner):**
  - addKey for the current key, then a fresh key at once if PIA refuses it.
  - When PIA's answer matches what gluetun holds, nothing is sent to gluetun: its own retries handshake again.
  - When it differs, the PUT sends the new private key, peer address, server key and port, with the same endpoint address.
  - Then `wg0.conf` is rewritten atomically (root 0600). The `after` leak test recreates gluetun from that file, so it must hold the live key.
  - **What gluetun holds is tracked in memory, not read back from the file.** A PUT that got no answer (gluetun applies, then answers, so a timeout may hide a change that took effect) is sent again by the next attempt. If traffic comes back first, the peer it carried is taken as live and written to the file.
  - **Between attempts the watcher keeps reading `wg0`.** Traffic that comes back by itself, with a new handshake, ends the restore.
  - **Retries come every 10 s.** Past class 1's 180 s the day is void anyway, so they slow down, doubling up to 60 s (`BACKOFF_MAX_S`).
  - **At most 3 fresh keys per outage** (`MAX_NEW_KEYS`). After that the last key is registered again, and `new_key_cap` is recorded. All three arms share one login, so churning keys could get it throttled (self-review I2).
  - **After an attempt, traffic has 12 s to come back** (`HANDSHAKE_WAIT_S`). WireGuard retries its handshake every 5 s.
- **The exit stays the same (R3, runner):**
  - The watcher never changes the server, the endpoint address, the firewall, routes or a container.
  - A reply naming another `server_ip` is refused and never applied (`server_moved`).
  - The collector's egress check stays the guard if PIA's exit address ever changed.
- **Measured end to end:**
  - Real-time tests use the shipped thresholds, with real subprocesses, real TLS to a local fake PIA, and the control-server child over HTTP to a local fake gluetun.
  - Across runs, a lost key was restored 12–14 s after the drop, with the same key or a fresh one.
  - The outage was 10.1–12.2 s, one or two lost probes, against the runner's ~30 s target.
  - addKey's real latency and gluetun's real loop restart are not in those numbers.
- **A drill (R4, runner):** `drill` registers a fresh key and swaps it in, then waits for the new handshake. It is a deliberate restore, one per arm at day start before the `before` leak tests, and it leaves each day with a freshly registered key.
  - Its records are `drill`, not `lost`, so a classifier never reads one as a loss.
  - A drill counts only its own registration, never the old key's traffic, and gives up after 3 attempts.
  - **A failed drill rolls back** (self-review I6): it registers the original key again, puts it back in gluetun and in `wg0.conf`, and records `rolled_back` with whether traffic returned. If it didn't, the arm needs a fresh `wg0.conf` from `pia-wireguard.sh` before its `before` leak test, which recreates gluetun from that file.
- **One watcher or drill per arm.** Both take an `flock` on `<stack>/secrets/.tunnel-watch.lock`. Two would register keys and swap the peer against each other (self-review I5).
- **The watch outlives failures** (self-review I3):
  - An exception inside one read or restore is recorded as `error` with its class only (never its message, which could carry a value), and the watch goes on after 10 s.
  - Untrusted JSON from PIA is parsed without raising, deep nesting included, and a property test covers both parsers (standards §2).
  - SIGHUP is ignored, so a dropped SSH session doesn't end the watch, and output to a closed terminal is dropped.
  - The run sheet should still start `watch` under a supervisor (`systemd-run --unit=tunnel-watch-<arm> -p Restart=on-failure …`), so a crash restarts it (Q2b).

## Leak guarantees and secrets

- **The arm's traffic never leaves its tunnel.**
  - The only packets the watcher sends from the arm's namespace go to 127.0.0.1:8000, gluetun's control server, from a child it starts there with `nsenter --net`.
  - addKey goes from the host's own namespace to the server's address on port 1337, as `pia-wireguard.sh` did at setup. Inside the arm's namespace, gluetun's firewall would block it anyway.
  - gluetun's firewall and our post-rules are untouched.
  - A paused gluetun is neither read nor restored: a restore under way gives up (`container_paused`). In the planned flow the watcher has already stopped by then: the `after` leak tests run after the coordinator stops the stacks, and the watcher ends when its gluetun goes.
- **TLS to addKey.**
  - It is pinned to the listed address and to PIA's CA (`vm/pia-ca.rsa.4096.crt`), and the server's name comes from PIA's server list by address when the watcher starts.
  - The name check works as curl's does: a subjectAltName DNS entry, or the subject's CN when there's none.
  - `VERIFY_X509_STRICT` is off for this one context. It is on by default from Python 3.13, and PIA's CA has no keyUsage extension, so strict mode refuses every chain it signs. A test pins both facts. The token and server-list hosts keep Python's defaults.
- **What's written:**
  - The events file and stdout carry times, outcomes, gaps, HTTP statuses, PIA's one-word status and the names of changed fields.
  - Never an address, key, token, password or PIA reply.
  - Every record is scrubbed with `round1-coordinator.py`'s patterns on top of that, and a record that needed it is marked `redacted`.
  - A PUT's error body can echo settings, so it's never read out.
- **The login and token (Q3, put to the owner by the runner):**
  - The login source is a path: `--login` (the kept-login file, `{username, password}`) or `--token` (a token file written at day start).
  - Each must be a root-owned regular file with mode 0600, never a link (checked on the open descriptor). The login is read only when a token is needed and dropped after the call. A token file's contents must look like a token. The token stays in memory and is refreshed after 12 h or after an auth refusal.
  - Neither ever goes in the repo, the round's folder or a log.
  - Whether the login may stay on lodestar-host for the round is the owner's answer. The watcher works either way. The token-only fallback depends on an unpublished lifetime.
- **The control-server key:**
  - `tunnel-watch.py auth-file` writes `<stack>/secrets/gluetun-auth.toml` (root 0600, 256 random bits). It is never replaced while it exists, since a running gluetun holds its key.
  - Its one role may `PUT /v1/vpn/settings` and nothing else.
  - The key goes to the child on stdin, never argv.

## compose.yaml (Q1, runner's grant)

- **A bind of `${LODESTAR_GLUETUN_AUTH:-/dev/null}` at `/gluetun/auth/config.toml`**, read-only, with `create_host_path: false`.
  - **Unset:** `/dev/null` reads as an empty auth file, and gluetun keeps its default roles. The cloud lane and every other user of the file are unchanged.
  - **Set to a missing file:** `up` fails, instead of Docker making a folder.
  - **When it takes effect:** gluetun reads it once, so it applies from the next day whose stacks are brought up with the variable set. The coordinator's `stack_env` sets it (Q2a, below).
- **Lodestar doesn't read gluetun's control server in round 1 (the runner's CMP-8a check).**
  - With the auth file, gluetun drops its unauthenticated default role, so `/v1/vpn/status` answers 401 to anyone without the key.
  - Lodestar watches only companions you added or it installed (`crates/lodestar/src/companion_wiring.rs`, `start`), and a round-1 day starts from a fresh data folder with none.
  - Detection runs only when you ask for it in the guided setup.
  - gluetun gates no plugin: the companion gate's map has only Prowlarr and the download clients (`crates/companions/src/requires.rs`, `MAP`). The DHT crawler isn't a gated plugin.
  - So no status-only role was kept. The side effect is safer: Lodestar, which shares the namespace, can no longer stop the VPN through `PUT /v1/vpn/status`.

## Handshake evidence and the class 1 rule

- **`tunnel-events-<arm>.jsonl` is the handshake evidence for CR-SPEC-R1 §8 (runner).** gluetun logs no handshakes (no non-test code logs or exposes them in v3.41.3).
  - **Record kinds:** one line per event (`lost`, each `attempt`, `restored`, `restore_failed`, `gave_up`), plus `start` and `stop`, and an `hour` summary per arm per hour.
  - **The `hour` summary:** reads, unread reads, paused reads, events, the highest handshake age and the longest receive stall seen. So "no gap" shows positively, not only by silence.
  - **The archive:** it should list the file with its SHA-256 (Q2c).
- **Two measures in each `restored` line:**
  - `handshake_gap_s` is class 1's measure (R1, runner): the last good handshake to the next, as the watcher read them. `over_clause1` is true past 180 s.
  - If `wg0` went unseen between them, `gap_is_bound` is true and the gap is only an upper bound; past 180 s, `over_clause1` is then null (N3).
  - `outage_s` is the probe rule's measure: the last read that saw traffic coming back to the first that saw it again. With `probes_at_risk` = ⌈outage / 10 s⌉ against `tunnel_loss_max` 0.01, that is 360 probes an hour (CR-SPEC-R1 §7).
  - **They differ:** a key lost just before a rekey gives a handshake gap well over 120 s with an outage of about 12 s.
  - **R2's "restored within 30 s" means the traffic outage, `outage_s` (runner, 2026-12-04, put to the owner in those words).** The watcher records `within_restore_s` against it.
- **R2 is the owner's call (runner).** The runner's proposed reading is: "a gap the watcher restored within 30 s, recorded, with the leak tests passing, isn't a handshake gap for clause 2".
  - **The watcher records the facts either way:**
    - `within_restore_s` against the named constant `RESTORED_WITHIN_S` = 30;
    - `over_clause1` against `CLAUSE1_S` = 180.
  - **If the owner accepts:** a day with restored outages on two tunnels can stand.
  - **If not:** clause 2 reads as written, and the watcher still saves a day where only one tunnel is hit.

## The coordinator and the run sheet (Q2, runner's grant at 2026-12-04T01:45Z, after X-cr-round1-day1-fixes merged)

- **(a) Every compose path for an arm carries `LODESTAR_GLUETUN_AUTH`** = `<stack>/secrets/gluetun-auth.toml` (`gluetun_auth` in `round1-coordinator.py`): `stack_env` and the leak test's own environment alike. `leak-test.sh` passes its environment on to compose.
  - Otherwise the leak test would recreate gluetun with the `/dev/null` mount, and `up -d lodestar` would recreate it again, because gluetun's configuration differs. The window would then run on a gluetun no leak test checked (self-review I4). A test checks every compose call and leak run carries the arm's own path.
  - `leak` and `up` refuse an arm whose auth file is missing, naming `tunnel-watch.py auth-file`. A missing bind source would otherwise fail inside the leak test, where it reads as a leak-test failure.
- **(b) The run sheet:**
  - §3 step 3: write each arm's auth file once, install `wireguard-tools` if missing, and place the login root-only at `/root/.lodestar-pia/login.json`. The owner's Q3 answer decides between that and a token file; the runner says which.
  - §6 step 2: `check`, then `drill`, for each arm, **after** the `before` leak tests and before `bring-up`.
  - §6 step 6: one `watch` per arm in its own `tmux` session, restarted after 10 s only on a crash (exit 1); it ends when its gluetun stops.
  - §6 step 10: check no watcher is left before the `after` leak tests.
  - A row in the "something goes wrong" table, and `/root/.lodestar-pia` added to the teardown.
- **Why the drill comes after the `before` leak tests, not before them (a departure from R4's wording; the runner's call, 2026-12-04).**
  - A drill needs the arm's gluetun running. Before a day's first leak test none is: the previous day's shutdown stopped the stacks, and a fresh round has none.
  - Starting gluetun by hand would need a raw compose command with five variables.
  - Each leak test ends by starting its arm's gluetun again (`leak-test.sh`, `gluetun_started`). The drill swaps the peer inside that same container without recreating it, so the gluetun the leak test checked is still the one the day runs.
  - `bring-up`'s exit check comes after the drill, so the day's exits are read on the drilled key. The `after` leak test recreates gluetun from the drilled `wg0.conf`.
- **(c) The record's place: `<day dir>/tunnel-events-<arm>.jsonl`, in the day's folder (the runner's call, 2026-12-04).** The arm's folder can't hold it: the collector refuses a run folder that isn't empty (`collect.py`, "Run directory is not empty"), and the drill runs before the collector starts.
  - The archive records each arm's `tunnel_events_sha256`, null when no watcher ran that day.
  - The manifest lists each day's `tunnel_events` by path and SHA-256, for the arms that have one.
  - `gate-round` doesn't check them yet. Like the gluetun logs, they're the runner's evidence. A gate-side hash check would be `analyze_cr.py`'s, which this slice doesn't own.

## The runner's review of 01a34fbd (fixed in one round)

- **B1. No tight addKey loop after the fresh-key cap.**
  - Only the first refusal of the current key in an outage skips the wait between attempts. Every other attempt waits its delay: 10 s, backing off past 180 s.
  - Before this fix, with the cap reached and PIA refusing the live key, the attempts ran back to back.
- **I1. An unreadable `wg0` is no evidence of a loss.**
  - Triggers run only on a successful read. After 10 s without one, the watcher writes one `unreadable` record, and `readable` when reads come back.
  - A restore that loses sight of `wg0` stops with `gave_up` (`unreadable`). It makes no further keys and writes no `restore_failed` without data.
- **I2. The peer gluetun holds survives a lost answer followed by a refusal.**
  - A refused PUT no longer clears the doubt left by an earlier unanswered one.
  - When traffic comes back with the outcome unknown, the watcher reads `wg show wg0 public-key` (it prints no private key). It takes as live whichever of the two candidate peers matches, and writes that to `wg0.conf`.
- **Smaller fixes:**
  - Outage and restore times use the monotonic clock; handshake ages stay on wall time against the kernel's. The loop's sleep is capped, so a clock step never stretches it.
  - `restore_failed` and the back-off also apply when no handshake was ever seen, measured from the last traffic received.
  - An events file that can't be written never stops a restore: the failure goes to stderr. The file must be a regular file with one link.
  - `write_conf` syncs the folder after the rename.
  - A gluetun that isn't running exits 4. The run sheet's `tmux` loop restarts the watcher on any exit but 0 and 4, so a crash mid-outage, whose check then fails with 3, comes back too.
- **Not done (optional in the review):** comparing network-namespace inodes instead of trusting the container's PID. A recreated container is caught by its new PID anyway.

## The runner's re-review of 7deebfaf (fixed in one round)

- **N1. A gap that opened and closed out of sight still shows in the record.**
  - **Before:** reads were failing while PIA dropped a key and then took it back. The record showed only `unreadable` and `readable`, and the hour summaries said no gap: a false negative in the class-1 evidence.
  - **The hour summary:** each newly seen handshake raises the hour's figures by its distance from the previous one. Refined by N3, below.
  - **The `readable` record** carries `unread_s` and the span's bound. N3 below gives the field names.
- **N2. No restart loop on the shared login.**
  - `watch` retries the passing problems at start inside the process: no `wg0` yet, an unreadable read, PIA's server list, gluetun's control server not answering, no token. The wait between tries doubles from 10 s to at most 300 s (`PREFLIGHT_BACKOFF_MAX_S`).
  - Only fatal setup errors exit 3. The run sheet's `tmux` loop backs off the same way, so even a lock refusal doesn't spin.
- **Smaller fixes:**
  - Every remaining timer runs on the monotonic clock: `wait_back`'s deadline, the delay between attempts and `GONE_AFTER_S`. A clock step can't end the watch.
  - A restore holds while `docker inspect` is failing, so nothing is sent on an unconfirmed PID.
  - `settle_live` matches the interface's key against every unanswered PUT, not only the last.
  - The first `start` record must be written, so a bad events path fails at launch.
  - Comparing namespace inodes was declined, and the runner agreed.

## The runner's review of 234ffcfd (its last round before the merge)

- **N3. An unseen span gives a bound, not a measure.** `wg show latest-handshakes` shows only the newest handshake, so rekeys inside a span the watcher couldn't see are invisible.
  - The `readable` record names its figure `handshake_gap_max_s`: the newest handshake before the span to the newest after it.
  - `over_clause1` is `false` when that bound, or with no new handshake yet the current handshake age, is 180 s or less: that rules a class-1 gap out. Otherwise it's `null`: it can't be ruled in or out.
  - The hour summary keeps the two apart.
    - `max_handshake_age_s` holds only gaps observed: handshakes read without a break between them.
    - `max_unseen_gap_s` holds the bounds across a span `wg0` went unseen, whether unreadable or paused.
- **How the runner reads it.** An unseen gap over 180 s is unknown for class 1. The runner judges it with that window's tunnel probes (`tunnel_loss`). It never counts as a gap by itself. The run sheet says the same.
- **Docker not answering is no stopped gluetun.**
  - `docker inspect`'s answer now tells the cases apart: not running, or "No such object", is stopped and ends the watch at once (exit 0).
  - Docker not answering is "unknown". After 15 s of that the watch ends with exit 5, which the restart loop starts again.
  - Preflight retries Docker not answering, and exits 4 only for a container that really is stopped.
- **The start retries:**
  - Signal handlers are in place before them, and a stop during a wait ends the watch within a read.
  - The events file is checked before preflight, so a bad path costs no token.
  - Local problems are tried again every 10 s without doubling: Docker, no `wg0` yet, an unreadable read, gluetun's control server.
  - Remote ones double from 10 s to 5 min: PIA's server list, a token.
- **A PIA token failure at start stays a passing problem (the runner's call).** It's tried again with the wait doubling from 10 s to 5 min, then at most once every 5 min per arm, with no cap on the number of tries. That pace is safe for the login the three arms share.
- **The run sheet's restart loop** drops its wait back to 10 s after a run of 30 min or more.
- **Step 10 explains why leftover `tunnel-<arm>` sessions are ended.** A watcher waiting in its restart loop would otherwise start again and attach to the gluetun the `after` leak test recreates.

## Security review

- **`/security-review` found nothing at or above its bar.**
- Its notes:
  - every subprocess takes an argv list, never a shell;
  - every root file is checked on its descriptor;
  - the pinned context loads only PIA's CA and requires a verified chain, and the name check runs before the token is sent;
  - clearing `VERIFY_X509_STRICT` drops only RFC 5280 strictness checks (runner-agreed);
  - the auth file narrows gluetun's control server;
  - no secret reaches an output.
- **One observation for later changes.** The private key and the API key cross the namespace's loopback as plain HTTP. That holds only while nothing in the namespace has `NET_RAW`: Lodestar's `cap_drop: ALL` today. A change that gave Lodestar `NET_RAW` would expose both.

## Accepted residuals

- **No live run against PIA or gluetun from here.** gluetun's PUT semantics are checked against its own code. The drill on lodestar-host at the next day's start is the first live run, and it happens outside any window.
- **A restore can still fail:** a server that was removed or is down, or PIA refusing every key. The watcher records `restore_failed` once past 180 s and keeps trying. The day is then judged as it would have been without the watcher.
- **A `wg0.conf` rewrite that fails** (a full disk) is recorded as `conf_written: false`. The live tunnel is restored, but the `after` leak test would then use the old key.
- **The gateway (`tunnel_target`)** is PIA's `server_vip`. Nothing public says whether it changes with a new key.
  - Each attempt records `gateway_changed` against the previous answer this run (never the address).
  - The collector's tunnel probes would show a change too.
- **The endpoint-port guards go stale on a port change.** The leak test and `block-lib.sh`'s host guard key on the endpoint port read at block start. If PIA moved the port, they'd keep the old one. PIA uses 1337 in practice.
- **Unfinished restores carry what they cost so far.** `restore_failed` and `gave_up` carry `outage_s` and `probes_at_risk`.
