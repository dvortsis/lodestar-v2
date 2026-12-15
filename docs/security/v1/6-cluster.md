# 1.0 security review 6: the cluster, worker mode and the companion manager

The method is [`README.md`](README.md). Blocking and important findings are held (§5): this page names only their id, severity, surface and status. Their detail is with the runner.

## 1. Head
- **Commit reviewed:** `22a8118ea164977af3654465bdcde8517c7832cf` (`main`).
- **Date:** 2026-12-15 (UTC). The review started at 20:30Z.
- **Slice:** M8-SEC-6.

## 2. Threat model
- **Assets:**
  - the cluster CA key, the coordinator's and workers' leaf keys, and join tokens;
  - the store and the search index: what a worker's results can make the coordinator store, index or serve;
  - the protection the child-safety core gives, judged again on the coordinator;
  - purge by worker, quarantine and re-verification (§19.4);
  - the coordinator's and the workers' availability (memory, CPU, disk, connection slots);
  - companion credentials, binaries and configuration;
  - the host that runs companions, and Lodestar's own data folder next to them;
  - peer addresses on workers ("no profiles of people", §19.6).
- **Attackers:**
  - a network client that reaches the cluster port without a certificate;
  - someone holding a stolen, expired or already used join token;
  - a compromised worker with a valid certificate, or one that has just been revoked;
  - a hostile coordinator, or one impersonated, as a worker sees it;
  - a client on the LAN reaching the API, with or without a login;
  - a compromised companion process or its HTTP API;
  - a tampered catalogue, download mirror or archive;
  - a local user on the host without Lodestar's privileges.
- **Entry points:**
  - **The cluster port:** `crates/cluster/src/server.rs` (accept, pre-auth limits, TLS, the WebSocket upgrade, the join exchange, sessions, revocation), `tls.rs`, `x509.rs`, `frame.rs`, `proto.rs`, `link.rs`, `coordinator.rs`, `join.rs`, `clock.rs`.
  - **Leases and placement:** `crates/cluster/src/leases.rs`, `have.rs`, `assign.rs`, `placement.rs`.
  - **What workers send the coordinator:** `crates/lodestar/src/cluster/*` (serve, intake, quarantine, filter, have, ops, placement); `crates/pipeline` (remote intake, the result codec, re-verification, the writer's commit); the cluster rows in `crates/store/src/workers.rs`.
  - **Worker mode:** `crates/lodestar/src/worker/*` (runtime, session, spool, DHT, have-filter, budget), `crates/lodestar/src/cli/worker.rs`, `crates/cluster/src/client.rs` and `worker.rs`.
  - **The API:** `crates/api/src/workers.rs`, `companions.rs`, `companions_guided.rs` and their DTOs.
  - **The companion manager:** `crates/companions/src/**` (manager, catalogue, fetch, extract, layout, inputs, config files, compose, adapter, credentials, guided, detect, configure, supervise, the Windows qBittorrent guide, FlareSolverr), `crates/lodestar/src/companions.rs`.
- **Trust boundaries:**
  - TCP into the TLS handshake, then the WebSocket upgrade, then frame and message decoding, then session state;
  - a join token and public key into an issued certificate;
  - a worker's results into intake, the coordinator's filter and the writer;
  - the coordinator's snapshots, grants and assignments into a worker's runtime;
  - the worker's on-disk spool back into the session on replay;
  - the API into the companion manager: fetch, verify, extract, spawn;
  - a companion's HTTP replies, logs, pid and sockets into detection, configuration and supervision.

## 3. What was checked
- **Hand reads.** Four fresh Opus reviewers each read one part of the surface. Each was given the code and the spec sections (architecture §18.10 and §19, the WK-* and CMP-* decisions), not anyone's view of the code:
  1. the cluster port, TLS, certificates, joining, frames and sessions;
  2. leases, placement, what workers' messages make the coordinator do, re-verification, quarantine, purge and the `/workers` routes;
  3. worker mode as a process: joining, keys on disk, the spool, and what it accepts from the coordinator;
  4. the companion manager and the `/companions*` routes.

  This session then checked every held finding against the code itself.
- **Checks at each entry point:**
  - bounds on sizes, counts, connections, queues and time;
  - panics, unbounded allocation and unbounded CPU reachable from peer, companion or archive input;
  - authentication and authorization on every route and message, error paths included;
  - identity taken from the certificate, never from a message;
  - fencing tokens on every report;
  - secrets in logs, responses, errors and files on disk;
  - signature and checksum before anything runs;
  - failing closed.
- **Entry points read against those checks:** each one below was read by hand against the checks above. Findings, if any, are in §4.
  - accepting connections on the cluster port, and its limits before authentication;
  - TLS 1.3, client certificates, pinning to the cluster CA, revocation and CA rotation;
  - join tokens: entropy, storage, single use, expiry and the issued certificate;
  - frame and message decoding, compression limits and message direction;
  - sessions, heartbeats, clock offsets, drain, pause and revocation;
  - leases, fencing, re-grants, hand-backs and per-worker caps;
  - remote results: the codec, intake, the content-safety re-judge and the writer's commit;
  - re-verification sampling, quarantine and purge by worker;
  - counters and rollups from workers;
  - relayed peer hints;
  - the `/workers` routes;
  - worker mode: the join token, first contact, keys and credentials on disk, the spool and its replay, the have-filter and filter snapshots, assignments, grants and updates;
  - the companion catalogue, downloads, checksums and archive extraction;
  - spawning companions: path, arguments, environment, privileges, the sandbox and resource limits;
  - pid files, adoption and stopping companions;
  - binding companions to loopback and the crawl interface;
  - companion credentials: generation, sealing, reveal and configuration files;
  - detection and the guided flow, including URLs the user enters;
  - generated compose files and Unraid templates;
  - the `/companions*` routes.
- **Known and not re-reported:** the ids the runner listed at step 0 (Track Q: S1-24, S1-25, S4-09, S4-34, S4-36, S7-03, S7-05, S7-06, S7-07, S7-08, S7-13, S7-14, S8-41, S8-64; code review: CLUSTER-01 to CLUSTER-07, CMP-01 to CMP-06, WK-11 to WK-13), and S6-01 to S6-09 from the earlier security pass (§4).
- **`/security-review`:** not run as a separate pass. The four hand reads applied the README §2 step 5 checks to every file in the surface. A scratch-branch run over the surface's 66k lines would have repeated them.
- **Tests re-run at the head:**
  - `cargo test -p lodestar-cluster`: 233 passed, 0 failed.
  - `cargo test -p lodestar-companions`: 569 passed, 0 failed (doc-tests included).
- **Fuzzing:** not repeated, by the runner's decision at step 0. M8-SEC-1 ran each of this surface's targets for an hour at its own head with no crash: `cluster_assign`, `cluster_have`, `cluster_frame`, `cluster_results`, `cluster_filter_snapshot`, `companion_archive` and `worker_spool` ([`1-network.md`](1-network.md) §3).

## 4. Findings

The Surface column names the part of this review's surface a finding is in. S6-01 to S6-09 come from the earlier security pass and are listed as the runner recorded them; this review's own findings start at S6-10.

| Id | Severity | Status | Surface | Summary |
|---|---|---|---|---|
| S6-02 | blocking | fixed on main, held | cluster | held until a release with the fix (§5) |
| S6-03 | blocking | fixed on main, held | cluster | held until a release with the fix (§5) |
| S6-10 | blocking | held | cluster | held until a release with the fix (§5) |
| S6-11 | blocking | held | cluster | held until a release with the fix (§5) |
| S6-01 | important | held | cluster | held until a release with the fix (§5) |
| S6-04 | important | held | companions | held until a release with the fix (§5) |
| S6-05 | important | held | companions | held until a release with the fix (§5) |
| S6-06 | important | held | companions | held until a release with the fix (§5) |
| S6-07 | important | held | companions | held until a release with the fix (§5) |
| S6-08 | important | fixed on main, held | cluster | held until a release with the fix (§5) |
| S6-09 | important | held | cluster | held until a release with the fix (§5) |
| S6-12 | important | held | cluster | held until a release with the fix (§5) |
| S6-13 | important | held | cluster | held until a release with the fix (§5) |
| S6-14 | important | held | cluster | held until a release with the fix (§5) |
| S6-15 | important | held | worker mode | held until a release with the fix (§5) |
| S6-16 | important | held | companions | held until a release with the fix (§5) |
| S6-17 | important | held | companions | held until a release with the fix (§5) |
| S6-18 | important | held | companions | held until a release with the fix (§5) |
| S6-19 | polish | backlog | worker mode | **Some files in the worker's data folder follow the umask and symlinks.** `<data>/cluster` is made with `create_dir_all` (the default mode). `coordinator.tmp` is written with `fs::File::create`, which follows a link and truncates (`crates/lodestar/src/worker/mod.rs`), and `worker.lock` is opened with `create(true)`. The DHT state is written with `File::create` plus a rename (`crates/dht/src/state.rs`), so with a loose umask other local users can read `dht-state.bin` (the routing table's node addresses). Each case needs a data folder another user can write to or read. The spool, the credentials file and `secrets.key` are already created private and without following links. **Fix:** create `cluster/` at 0700, as `create_private_dir` does, and open the temp, lock and DHT state files with `create_new` (or `O_NOFOLLOW`) at 0600. |
| S6-20 | polish | backlog | cluster, purge | **Purge leaves a worker's counter contributions in the fleet totals.** `purge_worker_rollups` (`crates/store/src/workers.rs`) deletes only the per-worker metrics (17 and 18). The fleet rows the same counters fed (rediscovered, dropped, scraped, DHT scrapes) and the grant-time "harvested" counts for that worker's keys stay. The code says so, and WK-13 lists only 17 and 18. **Fix:** since the per-worker rows mirror the fleet rows one to one, subtract them from the fleet rows during the purge, or say in the purge preview that fleet totals are kept. |
| S6-21 | polish | backlog | cluster | **`ClusterServer::outcome` doesn't check that the session is still current.** It relies on revocation evicting the worker's leases first; `report` and `fetched` then check the holder and the token, so this is sound today. A later path that evicts after the session stops would lose that guarantee. **Fix:** check the session generation in `outcome` too, or add a debug assertion and a comment. |
| S6-22 | polish | backlog | cluster, worker mode | **The join token can linger in memory or in a future log line.** `JoinRequest` (`crates/cluster/src/proto.rs`) derives `Debug` with the token in clear; nothing formats it today. On the worker, `frame::encode` builds an intermediate postcard buffer holding the token and frees it without zeroing. **Fix:** a redacting `Debug` for `JoinRequest`, and a zeroizing buffer for the join frame. |
| S6-23 | polish | backlog | cluster | **A revoked worker that stops reading keeps its TCP connection open for up to about 45 s.** `serve_session` waits in `send_on` (15 s send timeout), then `finish` sends `Stop` (15 s) and closes (15 s). Nothing the worker sends in that time is accepted: its fleet entry is gone, its leases are evicted and its session is no longer current. The worker is stopped within one heartbeat, as §19.8 asks; only the socket outlives it. **Fix:** race `send_on` against the stop signal, and skip sending `Stop` to a revoked worker. |
| S6-24 | polish | backlog | companions | **Config writes into a companion's home check the path, then use it by name.** `config_dir` (`crates/companions/src/manager.rs`) checks each component with `symlink_metadata`, and `write_atomic` (`crates/companions/src/config_files.rs`) then opens and renames by path. The companion can write its own home, so a compromised companion could swap a folder for a link in between, and Lodestar would write its 0600 `qBittorrent.conf` or `config.xml` into another folder the Lodestar user can write. The file name is fixed and the content is the companion's own config plus Lodestar's keys. **Fix:** walk the path from a dirfd of the home with `openat` and `RESOLVE_NO_SYMLINKS`, as the launcher already does for its grants, and use `renameat` within it. |

## 5. Cross-surface notes
- **S6-20** touches the store (`crates/store/src/workers.rs`), M8-SEC-8's surface.
- **S6-19** touches the DHT state file (`crates/dht`), M8-SEC-1's surface.
- **S4-34** and **S4-36** were left to this review by M8-SEC-4. S4-34 (a worker receives the whole filter configuration) is the recorded WK-8 design: the coordinator drops a worker's verdict and judges every remote result again, which this review confirmed. S4-36 is unchanged at this head and stays in the backlog.
- **S7-05** (companions, logs) stays held under M8-SEC-7; this review didn't re-read the companion log path.
