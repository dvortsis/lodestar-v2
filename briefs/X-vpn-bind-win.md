# X-vpn-bind-win (runner brief, 2026-11-29; runner slot)

- **Slice:** X-vpn-bind-win. Opus, core: network policy, the owner's leak protection, and the workspace's only `unsafe` outside the store.
- **Branch:** `slice/X-vpn-bind-win` from current `main`. X-vpn-bind-ui (#1191) merged at 2f0b02f5.
- **PR title (exact):** `X-vpn-bind-win: Windows crawl sockets set IP_UNICAST_IF and IPV6_UNICAST_IF, and the Windows refusal lifts`
- **Drive the PR with** `.claude/skills/steward/SKILL.md`. Only the runner merges.

## The owner's decision (`docs/owner-decisions.md` §2.90, read it in full)
- `crates/network-policy` may hold **one small, Windows-only `unsafe` `setsockopt`**. It sets `IP_UNICAST_IF` (the interface index in network byte order) and `IPV6_UNICAST_IF` (host order) on crawl sockets.
- It's built like §2.35's store exception:
  - the crate's `unsafe_code` lint becomes `deny` instead of `forbid`, keeping the rest in step with the workspace lints, as `crates/store/Cargo.toml` does;
  - the `#[allow(unsafe_code)]` sits on the smallest block, with a `// SAFETY:` comment;
  - nothing else in that crate or any other crate is covered.
- **A failure to set either option fails closed:** the pin is refused, exactly as any other pin failure is.
- **The bar:** a fresh Opus review plus `/security-review` before merge. Record the `unsafe` block in the decisions file.
- **Not a 1.0 cut gate** (§2.93). It lands in 1.0 if it's merged before the cut, otherwise 1.1.

## Read first
- `docs/decisions/2026-11-28-X-vpn-bind.md`, especially "Windows: refused until X-vpn-bind-win" and the Windows design behind the gate. That design stays as it is; this slice adds the option and lifts the gate.
- `docs/decisions/2026-11-28-X-vpn-bind-ui.md`: the settings field's Windows refusal and its help text.
- `crates/network-policy/src/iface.rs` (the Windows code behind `cfg(windows)`, `Guard::pin`), `crates/lodestar/src/settings/crawler.rs` (`WINDOWS_INTERFACE`, `check_interface`) and `crates/lodestar/src/settings/vpn_tests.rs`.

## What to build
1. **Set both options on every crawl socket on Windows,** at the pin: the DHT's UDP sockets, TCP dials and UDP tracker scrapes. Whichever families the guard's last check found, set each socket's own family option.
   - Take the index from the adapter the guard matched. Never look it up again per socket.
   - Prefer `windows-sys` if it's already in the lockfile (check `Cargo.lock`), so as not to add a dependency. If it isn't, ask the runner at step 0 before adding one.
2. **Make a failed set a refused pin** with its own `PinError` variant, so the DHT, dials and scrapes treat it as they treat any refused pin today. It never trips the guard on its own unless the error is `WSAEADDRNOTAVAIL`, as now.
3. **HTTP trackers stay off on Windows,** because reqwest gives no per-socket hook. Say so in the decisions file. Nothing changes there.
4. **Lift the refusal:**
   - Windows accepts a set interface at save, import and start (`WINDOWS_INTERFACE` and its refusal paths go);
   - the help text drops "Not available on Windows yet." in en and zh;
   - the e2e assertion on that sentence changes with it;
   - user docs that say Windows isn't supported change too (search `docs/user/`).
   - Check whether this changes the Search, Settings or Wizard size-limit entries. If it does, tell the runner the numbers before raising them.
5. **Tests:**
   - a `getsockopt` read-back on Windows CI: make a socket, pin it to loopback's interface index, and read both options back;
   - a byte-order unit test on every platform: the IPv4 value is the index in network order, and the IPv6 value in host order;
   - a fail-closed test: an invalid index is a refused pin, and nothing is sent;
   - the existing refusal tests turn into acceptance tests on Windows, and stay as they are elsewhere.

## Step 0
Before building, send the runner (send_message to `session_01EYhgh4JX3AmHzKXPjYCoUg`):
- the exact `unsafe` block you plan, as code;
- where the pin sets it for each socket kind;
- the dependency you'll use, and whether it's already in the lockfile;
- the files outside `crates/network-policy` you'll touch;
- an estimate of the changed lines.

## Owns
- `crates/network-policy/**`;
- the Windows refusal in `crates/lodestar/src/settings/{crawler.rs,vpn_tests.rs}`;
- the interface help strings in `web/src/lib/features/settings/messages/{en,zh}.json`, and the one e2e line in `web/e2e/settings.routes.test.ts`;
- `docs/user/` lines about Windows VPN support;
- `docs/decisions/*-X-vpn-bind-win.md`.

Ask the runner before touching anything else.

## Checks
- `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test` for the touched crates.
- In `web/`: `npm run check`, `npx vitest run` and `npx size-limit`, plus the settings e2e spec.
- Windows CI is the real test of the `unsafe` block. Read its job log for the read-back test, and quote the line in the PR body.
- No fixed sleeps, and never skip a test. No CPU load tests 06:00Z–15:00Z.
- A fresh self-review plus `/security-review` before the PR.
