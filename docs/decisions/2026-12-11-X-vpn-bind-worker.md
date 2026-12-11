# X-vpn-bind-worker decisions (#1407)

Follow-up to X-vpn-bind (`2026-11-28-X-vpn-bind.md`, #1167) and X-vpn-bind-win (`2026-11-29-X-vpn-bind-win.md`, #1199), under owner §2.85 (D8). A remote worker (`lodestar worker`) can now limit its crawl to one network interface, with the same fail-closed bind and VPN down pause as the main process. This supersedes X-vpn-bind's "a worker with it set refuses to start".

## The setting
- **`LODESTAR_DHT_INTERFACE`, or `dht.interface` in the worker's own `config.toml`.** A remote worker reads no settings from the app, so the variable is how container templates set it. The name follows the `LODESTAR_DHT_*` variables and the `dht.interface` key it stands for.
  - The variable wins over the file, as every `LODESTAR_*` variable does. Blank counts as unset (as `LODESTAR_TOKEN` and `LODESTAR_JOIN` do), so the file's value then applies.
  - Unset or empty is any route, and that path is unchanged: no guard, no task, no pinned socket.
  - The same rules as `serve` (`config.rs`): the platform's name rule (`crawl_interface_name`), and only `0.0.0.0` or `[::]` in `dht.bind` with an interface (`bind_allows_interface`). A value is never trimmed into a valid one. A bad value fails the start, naming where it came from, **before a join**, so a token isn't spent on a worker that can't run.
  - A variable that isn't valid Unicode (non-UTF-8 bytes on Linux, an unpaired surrogate on Windows) refuses the start, naming the variable, instead of reading as unset: unset would crawl by any route (fail open). Other `LODESTAR_*` variables keep reading such a value as unset. (Security review of #1407.)
  - Read at start only, like the main process's setting.
- **Read only by `lodestar worker`.** `serve` doesn't read the variable: its own setting is `crawler.interface` (X-vpn-bind-ui), and X-vpn-bind chose no variable for it. The worker's `--help` names the variable and the key.
- **No command-line flag yet** (step 0, see "Open"): `WorkerArgs` gaining a field changes two files this slice doesn't own.

## Binding: X-vpn-bind's code paths, not a fork
- **One `Guard`** (`lodestar_network_policy::iface::Guard::new`), checked every 2 s by its own `run` task, as `services.rs` does for `serve`.
- **The DHT:** the runtime sets the node's `dht::Config::guard` from `runtime::Config::vpn`, whatever the base carried, so its sockets are pinned by `lodestar_dht`'s own `bind`. With a guard, bootstrap names aren't looked up (`literal_bootstrap`), as in `serve`. BEP 33 scrapes ride the node. The worker doesn't use uTP (`dht_config()` leaves it off).
- **Peer connections:** the worker's `PeerWireFetcher` carries the same guard in `FetchOptions::guard` (`fetch_options`), so dials go through `pinned_dial` and are refused while it's down, as in `serve`. Peer hints from the coordinator are addresses only.
- **No tracker scrapes** run on a worker, so nothing else opens a crawl socket.
- **Not crawl traffic, so it keeps its route:** the connection to the coordinator (the cluster session, renewals, results). X-vpn-bind lists "the cluster's coordinator and workers" as not covered, and nothing in it says otherwise. A worker whose VPN is down stays connected, so its leases and results aren't lost.
- **Windows:** the pin is X-vpn-bind-win's (`IP_UNICAST_IF` / `IPV6_UNICAST_IF` set in `Guard::pin`), so a worker gets it unchanged. HTTP trackers don't apply (none on a worker).

## Fail closed and the pause
- **The DHT driver (`worker/dht.rs`)** follows the guard as the pipeline's DHT plugin does (`pipeline/src/dht.rs`):
  - no node starts while the interface is down (no node, so no packet);
  - a running node stops (its state saved) when the interface goes, or comes back as a new link (a new generation), so the next node starts on fresh sockets;
  - a start whose sockets can't be pinned (`iface::is_refused`, such as Linux before 5.7 without `CAP_NET_RAW`) logs `pipeline.vpn_pin_failed` once per streak, holds the guard down as `bind_failed`, and is retried after the worker's usual back-off (1 s doubling to 60 s). It never falls back to an unpinned socket. A start that works, the link going, or a target that isn't `Run` ends the hold;
  - a pin refused because the interface went meanwhile (`is_while_down`) waits for it again, without a back-off.
  - Its loop isn't shared with the pipeline's: the worker's driver also restarts for a new shard and lingers for a lost session (WK-10c), and `crates/pipeline` isn't this slice's. The guard, the pin, the hold and the codes are X-vpn-bind's own.
- **The runtime (`worker/runtime.rs`):** while the guard is down the pool pauses (`refresh_pause`) and nothing new is claimed (`sift`), as for a full spool: a dial would be refused anyway, and each refusal would cost a key an attempt. Fetches under way finish or fail on their pinned sockets.
- **The log:** the main process's own events, `pipeline.vpn_down` (Error, with the reason code) and `pipeline.vpn_up` (Info), once per change; down at start is logged at once. The reason is a code, never the interface's name.

## Follow-ups (the runner's answers to step 0)
- **Telling the coordinator: an accepted gap for now.** The brief asks for the pause in the worker's status to the server. The cluster protocol has no field for it: `Capabilities.egress` is sent only in `Hello` and nothing reads it, and `Heartbeat` carries counts only. Until then the coordinator sees a connected worker that finds and fetches nothing. Fail-closed holds without it. Follow-up **X-vpn-worker-status**: a cluster protocol field, the workers API and its OpenAPI files, and "VPN down" on Settings → Workers.
- **A `--interface` flag:** follow-up **X-vpn-worker-flag**. It needs `interface: None` in `cli/mod.rs`'s two `WorkerArgs` test literals and in `windows/service.rs`'s service pattern (a flag also makes the command line no longer a plain service `worker`, which is right: a service sets the variable or `config.toml`).
- **`serve` and the variable:** follow-up **X-vpn-serve-env**, high priority, to land before any guide or template mentions the variable. Someone could set `LODESTAR_DHT_INTERFACE` on the main container and expect its crawl pinned; `serve` ignores it today. The runner's choice: `serve` refuses the variable with a message pointing at its setting (`crawler.interface`), rather than honouring it, so `serve` has one way to set it.
- **The user guide** says a worker with the setting refuses to start "in this release": **D-vpn-guide** picks up the worker variable once this lands.
- **Saved BEP 42 node ids (pre-existing, not this slice):** a node id saved by a run without the interface was derived from the normal route's address, and goes out through the VPN once it's set. Follow-up **X-vpn-node-id-reset** looks at it.

## Tests
- `cli/worker.rs`: where the interface comes from and which wins (`the_crawl_interface_comes_from_the_variable_or_the_file`), bad values and a specific bind failing the start (`a_bad_crawl_interface_fails_the_start`), a variable that isn't valid Unicode refusing the start (`an_undecodable_crawl_interface_refuses_the_start`), the fetcher carrying the guard (`the_fetcher_dials_through_the_crawl_interface`), and `--help` naming it (`the_help_names_the_crawl_interface`).
- `worker/dht.rs`:
  - `an_interface_that_cant_be_pinned_holds_the_crawl_and_sends_nothing`, every platform: a probe that wrongly says up for an interface whose sockets can't be pinned (Linux: no such device; Windows: no index; elsewhere: unsupported). No node starts through two attempts, the guard reads `bind_failed`, the loopback bootstrap node hears nothing, and the hold ends when nothing is to be started.
  - `a_pinned_node_follows_the_interface_down_and_back`, Linux and Windows: a guard on loopback (`lo`'s real check on Linux, loopback's link on Windows). No node while down; up, a node reaches its bootstrap node (that its sockets went through the pin is `lodestar_dht`'s `vpn_bind` test: the pin count is one for the whole process); down, it stops; back, a fresh node.
- `worker/runtime.rs` `a_down_interface_pauses_the_pool_the_claims_and_the_dht`, Linux and Windows: the pool pauses, claims stop and the DHT stops while down; all resume when it's back, with one down and one up seen.
- Every wait is a condition with a deadline of at least 10 s.
- **Not proven in CI:** a real VPN adapter or a real interface flap (as X-vpn-bind); the main process's pin tests cover the sockets themselves.
