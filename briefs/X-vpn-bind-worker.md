# X-vpn-bind-worker (builder brief, 2026-12-11)

**Slice:** X-vpn-bind-worker (read its runner/slices.yaml entry and notes on main). Core, Opus. Untrusted network input and a privacy control: run /security-review if you can, else say so; the builder runs a fresh Opus review.
**Branch:** `slice/X-vpn-bind-worker` from current `main`.
**PR title (exact):** `X-vpn-bind-worker: lodestar worker can crawl only through one network interface too`
**Owns:** `crates/lodestar/src/cli/worker.rs`, `crates/lodestar/src/worker/**`, `docs/decisions/2026-12-11-X-vpn-bind-worker.md`. Refine owns at step 0: a shared helper in another crate that X-vpn-bind created may need a small export; anything beyond that, stop and ask.

## Source
X-vpn-bind (and X-vpn-bind-win, X-vpn-bind-ui) on main: read their decisions files and code first. A remote worker reads no settings, so it needs a worker flag and env var giving the same fail-closed bind (crawl sockets pinned to the named interface or address; refuse to start, or pause, when it's missing or down) and the same VPN-down pause and its reporting as the main process. Reuse X-vpn-bind's code paths; don't fork its logic.

## Do
1. Flag and env var (names consistent with X-vpn-bind's setting and existing worker flags), wired through the worker's crawl sockets only; control/lease traffic to the main server keeps its route unless X-vpn-bind's decision says otherwise (say which in the decisions file).
2. Fail closed: a named interface that doesn't exist or goes down pauses crawling and says so in the worker's log and its status to the server; nothing goes out unbound.
3. Tests: unit tests for parsing and the pause path; an integration test that a pinned worker socket binds where expected (loopback is fine); Windows behaviour per X-vpn-bind-win.
4. Docs: the worker's CLI help and the decisions file. A user-guide line for workers is a follow-up unless docs/user already has a workers page you own nothing of (name it as follow-up).
5. No migration, no on-disk format change, no new unsafe. Stop and ask if any is needed.
