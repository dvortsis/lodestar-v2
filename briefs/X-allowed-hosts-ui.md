# X-allowed-hosts-ui: allowed host names in the templates and the guide

Runner brief, 2026-12-14. Runner records r54 sliced it (`runner/slices.yaml`). Helper slice (Sonnet), reviewed by a fresh Opus reviewer before merge. It must merge before the 1.0 cut (R-v1-cut).

- **Who decided:** the runner, building on the owner's word (2026-12-13, "Continue as the orchestrator with up to 4 slots"). It comes from the review of #1476.
- **Branch:** `slice/X-allowed-hosts-ui` from current `main`.
- **PR title (exact):** `X-allowed-hosts-ui: Allowed host names in the Docker and Unraid templates and the guide`
- **Owns:** `packaging/**`, `docs/user/**`, `docs/decisions/*-X-allowed-hosts-ui.md`. Ask the runner for anything else (for example the top-level `README.md`) before touching it.

## Background
#1476 made Lodestar answer only requests whose host it accepts. Read `docs/decisions/2026-12-14-X-sec-cr-api.md`, section "Names Lodestar answers to", for the exact rules:
- IP addresses, one-label names, `.localhost`, `.local`, `.lan`, `.internal` and `.home.arpa` names, and requests without a host are accepted.
- Any other name must be listed in `http.allowed_hosts` (`config.toml`), or in `LODESTAR_HTTP_ALLOWED_HOSTS` as a comma-separated list that replaces the file's. It is read at start only.
- Anything else gets `421 Misdirected Request`.
Confirm each fact against the code (`crates/api/src/extract.rs`, `crates/lodestar/src/config.rs`) before you write it down.

## Do
1. **Step 0:** list the template, compose and installer files that set Lodestar's environment, and the guide pages a reader meets the setting on. Give a line estimate. Message the runner and wait for `go`.
2. **Templates:**
   - The Unraid template for Lodestar gets an optional, empty-by-default `LODESTAR_HTTP_ALLOWED_HOSTS` variable, with a one-line description.
   - The Docker compose examples get a commented-out line.
   - The Windows installer: say at step 0 whether it has a place for it (`config.toml` is fine).
   - Don't change any default.
3. **Guide** (`docs/user/`, using the `user-docs` skill, which layers on `github-docs`):
   - a short section on the names Lodestar answers to and when to add one (a reverse proxy, dynamic DNS, a Tailscale `ts.net` name, an app such as Sonarr or Prowlarr that uses such a name);
   - how to set it in Unraid, Docker and Windows, and that it needs a restart;
   - what the 421 page or error means;
   - a reverse proxy must forward the original `Host` header (for example `proxy_set_header Host $host;` in nginx; Caddy and Traefik do this by default; check each before you write it).
   - Recommend the safe choice: keep the web UI on the home network and use a VPN for remote access (`user-docs` §6). The list is for names the user really uses, not a wildcard.
   - Run the skill's gates (`docs_tool.py sync`, `lint_docs.py --strict`, `sync --check`) and put the `LINT:` line in the PR body.
4. **Checks:** `python3 packaging/docker/check_compose.py` and its tests if you touch compose files, plus any packaging test that covers the Unraid XML.
5. **Decisions file:** `docs/decisions/2026-12-1x-X-allowed-hosts-ui.md`.

## Rules
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`. The runner merges.
- One PR, under 1,500 changed lines.
