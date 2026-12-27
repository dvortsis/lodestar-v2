# X-source-says-listener decisions

A source whose program on this computer runs under an account Lodestar doesn't trust says so, and leads to the approval (runner, 2026-12-27). Until now the refusal read as "no answer from the source". Prowlarr's own Linux instructions and Windows service run it under an account of its own, so this is an ordinary set-up. Refines `2026-12-16-X-sec-S6-18b.md` and `-2.md`; what is trusted and how an approval is checked don't change.

- **The refusal has its own error and codes:** `listener_untrusted` and `listener_unverified`, as a connection test's. The client itself reports it, so a plugin that reports nothing (the download client) still shows it. It ends with any answer, or when nobody listens there any more.
- **It isn't the host's failure:** no growing back-off. The source keeps running and asks at its own poll interval (15 minutes for Prowlarr and Jackett), and `/healthz` isn't affected (`2026-12-27-X-healthz-sources.md`).
- **One warning in the log when it starts** or its reason changes, `integrations.source_listener_refused`, with the source and the code. No address.
- **The source's own refusal names the listener, in place of a test** (runner): `POST /sources/{id}/listener`. A signed-in session, same-origin JSON, the connection tests' limit of four at once. It takes no address: it reads who listens at the source's saved one, and sends nothing there. It names nobody unless the running source's last check was refused as untrusted, on settings that aren't waiting for a restart.
- **The approval is the same one:** the same component, route, password and ten-minute window.
- **An approval is also kept for the port of the saved Prowlarr/Jackett address** (runner; flagged to the owner under `docs/owner-decisions.md` §2.19), as for a download client's. Before, only the Integrations settings kept one, so it would have been dropped at their next save or a restart. It ends when the source is saved with another port or purged, unless a download client or the Torznab endpoint names that port too. The clean-up is part of the save, the purge and a companion's hand-over: it runs whether or not anyone waits for the answer.
- **Up to 15 minutes after an approval** (runner, for 1.0): the source gets through at its next poll, and the row says so.
- **The download client as a source** points to Settings → Integrations, where the same address has its test and approval. No other source sends a login or key to an address a person enters.
- **A refused SOCKS5 proxy on this computer** still reads as a failed connection. The listener refused there is the proxy, not the source.

## Tests
- `crates/sources`: the error, the health code, no back-off, the proxy case; `tests/listener_log.rs`: one log line when a refusal starts, not one per try.
- `crates/sources-plugins/tests/{prowlarr,clients}.rs`: shown at the first request, asked again once a poll, gone with an answer; a refused request isn't a Usenet hit, and a refused export isn't a try.
- `crates/api/tests/ops.rs`: who gets a name and who doesn't.
- `crates/lodestar/src/ops/tests.rs`: the approval ends with a save, a purge and a hand-over, also when the request is dropped.
- `crates/lodestar/src/settings/listeners_tests.rs` and `crates/lodestar/tests/consent_gate.rs`: the source's port keeps its approval across a start and ends with the address.
- `web/src/lib/features/sources/ListenerNote.test.ts`.
