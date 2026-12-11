# X-vpn-bind-win-proof (builder brief, 2026-12-11)

**Slice:** X-vpn-bind-win-proof (read its runner/slices.yaml entry on main). Core, Opus. Fresh Opus review.
**Branch:** `slice/X-vpn-bind-win-proof` from current `main`.
**PR title (exact):** `X-vpn-bind-win-proof: A Windows test that a pinned crawl socket sends by its interface only`
**Owns:** `crates/network-policy/tests/**`, `docs/decisions/2026-12-11-X-vpn-bind-win-proof.md`.

## Source
docs/decisions/2026-11-29-X-vpn-bind-win.md (#1199), docs/owner-decisions.md §2.90, and the pinning code in crates/network-policy on main. A behavioural proof that a socket pinned by X-vpn-bind-win's Windows path sends only by its interface: no new unsafe, no getsockopt read-back (that stays with owner queue item 48).

## Do
1. A Windows-only integration test (cfg(windows)) that proves behaviour, for example: pin a UDP and a TCP socket to loopback's interface index/address and show a send to a non-loopback destination fails (or never reaches) while a loopback send works; and pinned to a non-loopback interface, a loopback-only destination is refused or unreachable — pick what Windows actually guarantees and say so in the decisions file. If CI runners lack a usable second interface, the test must still prove something real and skip only the part that needs it, with a printed reason (never silently pass).
2. No fixed sleeps; condition waits with deadlines ≥ 10 s; no external network needed.
3. This machine is Linux: you can't run the test here. Make it compile-check on Linux where possible (`cargo check -p <crate> --tests --target x86_64-pc-windows-gnu` only if that target is already installed; don't install toolchains), and rely on CI's Windows jobs. Iterate through CI if it fails, push once per round.
