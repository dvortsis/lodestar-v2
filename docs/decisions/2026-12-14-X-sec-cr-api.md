# X-sec-cr-api decisions

Fix for APISEC-02 (important), surface the web server and API, and APISEC-03 (important), surface sign-in (code review, area 07). Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5).

## Names Lodestar answers to (APISEC-02; §2.19, flagged by the runner)
- **Every path answers only requests whose host it accepts:** the API, the status page, metrics, the health check and the UI. Any other request gets `421 Misdirected Request`: the error envelope (`host_not_allowed`) under `/api/`, plain text elsewhere. Both say to open the page by its IP address, or to add the name to `http.allowed_hosts` (or `LODESTAR_HTTP_ALLOWED_HOSTS`) and restart.
- **Accepted without an entry:**
  - any IP address;
  - a one-label name (`localhost`, `tower`, a container's name);
  - names ending `.localhost`, `.local`, `.lan`, `.internal` or `.home.arpa`;
  - a request with no host at all (some command-line tools).
- **`http.allowed_hosts` lists other names.** Each entry is an exact name, or `.example.com` for that domain and every name under it. It is set in `config.toml`, or in `LODESTAR_HTTP_ALLOWED_HOSTS` as a comma-separated list that replaces the file's. It is read at start only. An entry that isn't a host name stops the start, and the error names it. The app has no setting for it yet: follow-up `X-allowed-hosts-ui` adds the Docker and Unraid template field, a read-only display and the guide's section.
- **Who adds a name:** anyone who opens Lodestar by a public, dynamic-DNS, reverse-proxy or other dotted name, a Tailscale `ts.net` name among them. So does anyone with an app (Sonarr, Radarr, Prowlarr) that reaches the API or Torznab feed by such a name; that app gets the JSON 421. IP addresses, `localhost`, LAN names and container names need no entry.

## Password work at once (APISEC-03; §2.19, flagged by the runner)
- **At most 4 password checks or hashes (`HASH_SLOTS`) run at once**, across every caller and address: sign-in, setup, password changes and every confirmation of a change.
- **A request waits up to 2 s (`HASH_SLOT_WAIT`) for a free slot.** It waits in async code, before any blocking thread is used. If no slot frees up, it gets the existing `429 rate_limited` and spends none of its address's attempts.
- **Every Argon2 run holds a slot.** The Argon2 functions take one as an argument, and only `Auth` makes them. The plain `Auth::login`, `setup`, `confirm` and `change_password` take a free slot without waiting, for tools and tests. The filters' confirmation frees its slot once the password is checked.
- **Who notices:** a fifth sign-in or confirmation that arrives while four are running waits for one of them.

## Tests
Each fails without its change.
- `crates/api/src/extract.rs`: `built_in_hosts_are_answered_and_others_need_the_list`, `allowed_host_entries_must_be_names`.
- `crates/lodestar/src/http.rs`: `requests_must_name_an_allowed_host` (every route, both refusal bodies, the accepted names).
- `crates/lodestar/tests/serve.rs`: `served_router_checks_the_host` (the app as `serve` builds it).
- `crates/lodestar/src/config.rs`: `allowed_hosts_come_from_the_file_or_the_environment`.
- `crates/api/src/auth.rs`: `concurrent_sign_ins_stay_within_the_slots`, `password_work_waits_briefly_for_a_free_slot`.
