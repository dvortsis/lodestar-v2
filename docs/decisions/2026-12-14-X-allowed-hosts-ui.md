# X-allowed-hosts-ui decisions

Follow-up to `2026-12-14-X-sec-cr-api.md` ("Names Lodestar answers to"). Runner's slice, building on the owner's word of 2026-12-13; no default changes.

- **Optional, empty `LODESTAR_HTTP_ALLOWED_HOSTS`** in the Unraid templates for Lodestar and the gluetun variant (advanced, "Allowed host names"), a commented-out line in `docker-compose.yml`, and a row in `packaging/docker/README.md`. The worker template has none: a worker serves no web UI.
- **Windows and Linux:** the installer and the systemd unit get nothing. `config.toml` in the data folder is the place, because a Windows service variable is lost on every update (`docs/user/04`, section 4.8).
- **Guide:** a part "Open Lodestar by a name" in `docs/user/03` section 3.1, marked newer than v0.5.1. It leads with the VPN recommendation, says a name is not a wildcard, and says a restart is needed. A 421 row in 6.1 and 7.5, plus Appendix B, glossary and revisions.
- **Reverse proxies:** only nginx's `proxy_set_header Host $host;` is written. Caddy's and Traefik's defaults weren't confirmed from their official docs (the docs hosts were unreachable from the build session), so the guide tells the reader to check their proxy's documentation.
- **Deferred:** the read-only display of the list in the app, named in the first decision, isn't in this slice (brief scope: templates and guide). It needs its own slice.
- **Known gap (code, not docs):** a blank `LODESTAR_HTTP_ALLOWED_HOSTS` (the template's empty field) replaces the file's list with an empty one, unlike `LODESTAR_WATCH_DIR`, which treats blank as unset. The guide says to use the template field on Unraid and Docker. Treating blank as unset is a one-line follow-up in `crates/lodestar/src/config.rs`.
