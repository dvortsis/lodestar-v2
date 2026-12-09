# X-pia-region-id-check (builder brief, 2026-12-09)

**Slice:** X-pia-region-id-check (its runner/slices.yaml entry is in the runner's PR #1385; don't add or edit it). Opus (parses untrusted input). Fresh Opus review plus /security-review.
**Branch:** `slice/X-pia-region-id-check` from current `main`.
**PR title (exact):** `X-pia-region-id-check: The test VM's PIA login checks region ids by the step's own rule`
**Owns:** `infra/dev-vm/pia-login.sh`, `infra/dev-vm/tests/**`, `docs/decisions/2026-12-09-X-pia-region-id-check.md`. Never `infra/pia-bridge/**`, `infra/fleet/**`, `infra/operator/**` or `.claude/**`.

## Source
`docs/decisions/2026-12-08-X-pia-login-case.md` and #1370's review (runner records r49, in #1385): `us_wg_regions()` takes a region only if its id is a string, but doesn't check the id by the reviewed step's (`infra/pia-bridge/vm/pia-wireguard.sh`) own region-id rule in jq. One malformed US region can then make the whole selection fail closed, so every region drops.

## Do
1. Read the step's region-id rule in `infra/pia-bridge/vm/pia-wireguard.sh` (read only). Apply the same rule in `us_wg_regions()`'s jq filter so a region whose id fails it is skipped alone, and the others are still offered. Keep the selection otherwise as it is (US, WireGuard servers, not offline, no port forwarding, the server-name check), and keep `@tsv` one line per region.
2. Never loosen anything: an id the step would refuse must still never be offered or accepted, including one given on the command line or read from the kept store (check how `$region` from argv and `$store/region` is validated today; if it isn't checked against the list, say so in the report rather than widening scope).
3. Tests in `infra/dev-vm/tests/test_pia_login.py`, following its pattern (local lists, no network, no root): one malformed US region among good ones leaves the good ones offered; ids the step refuses are skipped; the existing tie-to-the-step test gains the region-id rule so drift on either side shows.
4. Decisions file: what the rule is, where it is copied from, and what a malformed region now does.
5. No cloud calls, no network. CI must stay green.
