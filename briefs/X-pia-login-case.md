# X-pia-login-case (builder brief, 2026-12-08)

**Slice:** X-pia-login-case (runner/slices.yaml). Opus (parses untrusted input). Fresh Opus review plus /security-review.
**Branch:** `slice/X-pia-login-case` from current `main`.
**PR title (exact):** `X-pia-login-case: Accept PIA server names with capitals in pia-login.sh`
**Owns:** `infra/dev-vm/pia-login.sh`, `infra/dev-vm/tests/**`, `docs/decisions/2026-12-08-X-pia-login-case.md`.

## Source
`docs/decisions/2026-11-29-runner-records-r27.md`: `pia-login.sh`'s server-name check accepts lower case only; PIA's server names now have capitals, so no US region passes.

## Do
1. Copy the reviewed WireGuard step's check (accept A-Z, lower-case the name, then the same hostname check). Do not edit that WireGuard step or anything outside owns (not `infra/pia-bridge/**`, not `infra/fleet/**`).
2. Never loosen what a name may hold beyond adding capitals: same allowed characters, length and shape.
3. Tests in `infra/dev-vm/tests/`: capitalised names pass and come out lower case; names with any other new character still fail; follow the existing test pattern there.
4. No cloud calls, no network. CI must stay green (shellcheck or whatever CI runs on these files).
