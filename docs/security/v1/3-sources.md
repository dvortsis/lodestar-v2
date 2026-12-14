# 1.0 security review 3: sources, feeds, importers, plugin egress, credentials and consent

The method is [`README.md`](README.md). Blocking and important findings are held (§5): this page names only their id, severity, surface and status, and their detail is with the runner. The three important findings whose detail was already public (S3-05, S3-19, S3-20) are written in full; §4 says why for each.

## 1. Head
- **Commit reviewed:** `da78322243328f66a936888f0d5a323d2825662b` (`main`).
- **Date:** 2026-12-14 (UTC). The review started at 10:49Z.
- **Slice:** M8-SEC-3.

## 2. Threat model
- **Assets:**
  - source and account credentials: indexer-manager API keys, enrichment API keys, IRC passwords, download-client and companion credentials, SOCKS5 credentials, sealed at rest;
  - the host, and the services on its LAN, its loopback and the cloud metadata endpoint, reachable through a source's requests;
  - the user's IP address and privacy: egress must follow the configured route (direct, SOCKS5, interface or bind address) and its kill switch;
  - the store: its integrity, its size, and `private_source` isolation (items from private sources never served by Torznab or export, nor sent into public peer finding);
  - the child-safety intake: every item from every source and importer reaches the filter before storage;
  - consent state: no source on without the admin, under the consent class its manifest declares;
  - availability: memory, CPU, disk and file handles.
- **Attackers:**
  - a source the user added: a feed host, an indexer manager or one of its indexers, an enrichment API, a tracker, a Nostr relay or event author, a Lemmy instance or post author, an IRC network or a user on it;
  - a network attacker on the path to any plain-http source;
  - DNS that an attacker controls (rebinding against the egress checks);
  - an untrusted import file (a Magnetico database) or a hostile or compromised bitmagnet PostgreSQL server;
  - a client on the LAN, with or without a login, reaching the sources, jobs, settings and webhook routes;
  - a crafted settings file handed to the admin;
  - a compromised companion returning hostile data.
- **Entry points:**
  - **Networking:** `crates/sources/src/{http,egress,ws}.rs`, the transport in `crates/integrations/src/net.rs` and `net/*`, `crates/network-policy`, `crates/pipeline/src/egress.rs`.
  - **Feeds and plugins:** `crates/sources-feeds/src/*` (RSS, JSON, Torznab, Nostr and its signatures, Lemmy, and every enrichment client), `crates/sources-plugins/src/*`, `crates/sources/src/{parse,claims,identify,enrich,terms,state,funnel,plugin,manifest}.rs`.
  - **IRC:** `crates/sources-irc/src/*`.
  - **Importers:** `crates/sources-importers/src/*`, `crates/lodestar/src/cli/import*`, the jobs routes, torrent upload, the watch folder, settings import.
  - **Consent and credentials:** `crates/sources/src/consent.rs`, `crates/pipeline/src/control.rs`, the `/sources*` routes (`crates/api/src/ops.rs`), `/settings*`, `/webhooks/{integration}`, `crates/lodestar/src/{ops,services,torrent_cache,companion_wiring}.rs`, `crates/integrations/src/secret.rs`.
- **Trust boundaries:**
  - network bytes into the feed, JSON, XML, WebSocket and IRC parsers;
  - DNS answers and redirects into the egress address checks;
  - an import file or database into the importer driver and the store;
  - an API request into consent, enable and credential state;
  - a settings file into source configuration and secrets;
  - a source's output, through claims and the filter, into the store.

## 3. What was checked
- **Hand reads.** Five fresh Opus reviewers each read one part of the surface. Each was given the code and the spec sections, not anyone's view of the code:
  1. the shared networking layer: fetch limits, redirects, SSRF, DNS rebinding, every egress route and the kill switch, WebSocket;
  2. parsing of untrusted feed and API content, and every per-source plugin;
  3. every import path: Magnetico, bitmagnet, the driver, the CLI, jobs, upload, the watch folder, settings import and export;
  4. consent, first-run gates, every enable path, and source credentials;
  5. the IRC announce client.

  This session then checked every held finding against the code itself.
- **Checks at each entry point:**
  - bounds on sizes, counts, depth and time, and decompression;
  - redirects, scheme downgrades, and credentials across a cross-host redirect;
  - address checks on the address actually connected (rebinding);
  - every connection a source makes going through its egress route, with no direct fallback;
  - secrets at rest, in responses, logs, errors and `Debug`;
  - consent and authorization on every path that turns a source on or changes where it sends;
  - every item reaching the filter before storage;
  - no panic, unbounded allocation or unbounded CPU from untrusted input.
- **Entry points read against those checks.** Each one below was read by hand. Findings, if any, are in §4. Each line notes some of what holds; none is a complete list.
  - **The HTTP kit, the guarded client and its resolver, every egress route, WebSocket and the kill switch.** Redirects are never followed implicitly. Each hop is a new checked request: https to http is refused, and a cross-origin hop keeps only allow-listed headers. Credentials in URLs are refused. There's no cookie store and no Referer. Bodies are capped (16 MiB buffered, 1 GiB streamed, with per-chunk idle waits). reqwest is built without decompression. Address classes include metadata, CGNAT, NAT64 well-known and local-use, 6to4, Teredo and IPv4-mapped. Proxy environment variables are off.
  - **Feed and API parsers.** XML refuses DTDs and resolves only the five entities. Depth, element, item, attribute and text caps are checked on raw lengths. The bounded JSON reader has depth and value caps. Hash, base32 and magnet parsing use exact lengths and no unchecked slicing. Only `xt` is read from magnets. URLs from feed content are never fetched. External references are sanitized and capped. Claims are clamped on every emit.
  - **Nostr and Lemmy parsers, as merged** (they aren't wired into the binary). Nostr recomputes the event id, verifies BIP-340 signatures and maps only kind 2003. Lemmy's magnet scan is linear and its posts are capped.
  - **Each plugin's credentials and hosts.** The indexer manager's privacy rule fails closed, and it follows no redirects. Enrichment hosts are fixed. The torrent cache refuses private keys and re-checks before each request.
  - **Scheduling.** The poll gate is taken before a blocked unit fails, so no plugin's retry loop can spin. Pagination is bounded.
  - **The IRC client** (not wired into the binary). Line, tag and parameter caps; CTCP and DCC ignored; TLS by default with no STARTTLS; credentials only over TLS; SASL fails closed; back-off with jitter; flood and output-queue caps; the kill switch raced against every connect, read and write.
  - **Magnetico.** Opened read-only, no-follow, defensive, untrusted schema, no triggers or views, no extensions, with SQLite limits, a progress-handler deadline, query-plan checks and guarded lengths. Path rules refuse UNC and device paths and links that escape.
  - **The import driver, the CLI and the jobs routes.** Import sources are chosen by the CLI only; `/jobs` refuses import jobs.
  - **Torrent upload and the watch folder** are judged before storage.
  - **Settings import and export.** Export carries no secrets. Import skips secrets and can't touch sources, consent or egress.
  - **Consent.**
    - One enable decision runs under the store lock.
    - At every start, External and Account sources are switched off until their consent text is approved.
    - Acknowledgements bind the exact text version.
    - Account, Restricted and Overlay sources need the fresh password on every enable.
    - No enable path exists from config, the environment, the CLI, settings import or companion hand-over.
  - **Credentials.**
    - Sealed with XChaCha20-Poly1305 under a per-plugin, per-name context.
    - Never returned; redacting `Debug` impls.
    - Bounded in number and size.
  - **Inbound webhooks.** The token is checked before the body, in constant time. Bodies are capped at 256 KiB, and tries are rate-limited per IP.
  - **Disable and purge** stop the source's traffic. Every egress request re-reads whether the source is on.
- **Known findings re-checked at the head** (the runner's list; ids only):
  - **The fix holds:** PIPE-04, SRC-01, SRC-03, SRC-07, IMP-02, WIRE-02, CMP-06 (with the limits its decisions state), X-sources-bind-held.
  - **Their fix slices haven't merged, so they're still open under their own ids:** IMP-01, IMP-03, SRC-04, SRC-05, SRC-06. They are reported to the runner, not given new ids.
- **`/security-review`:** not run as a separate pass. The five hand reads above are the review (README §2 step 5).
- **Tests re-run at the head:** see §3.1.
- **Fuzzing:** the surface's fuzz targets (the feed, plugin, IRC and importer targets in `fuzz/`) weren't run: `cargo fuzz` and a nightly toolchain aren't installed in this container. The coverage gaps are in S3-15.

### 3.1 Tests
- `cargo test -p lodestar-sources -p lodestar-sources-feeds -p lodestar-sources-plugins -p lodestar-sources-importers -p lodestar-sources-irc -p lodestar-network-policy -p lodestar-tracker-scrape` at the head: 1,744 passed, 0 failed, 3 ignored, across 93 test binaries.
- This container has no PostgreSQL server, so the bitmagnet PostgreSQL tests (`bitmagnet::pg_tests`) returned early without `LODESTAR_TEST_POSTGRES` and prove nothing here; CI runs them against a server. No finding in §4 relies on them.

## 4. Findings

The Surface column names the part of this review's surface a finding is in.

| Id | Severity | Status | Surface | Summary |
|---|---|---|---|---|
| S3-06 | blocking | held | importers | held until a release with the fix (§5) |
| S3-01 | important | held | source credentials, consent | held until a release with the fix (§5) |
| S3-02 | important | held | IRC sources | held until a release with the fix (§5) |
| S3-03 | important | held | plugin egress | held until a release with the fix (§5) |
| S3-04 | important | held | plugin egress | held until a release with the fix (§5) |
| S3-05 | important | open; fix slice to follow (runner) | enrichment plugins | **AniDB records come over plain HTTP.** The AniDB record API is plain HTTP (`crates/sources-plugins/src/anidb.rs`), recorded as a runner decision in `docs/decisions/2026-11-16-ENR-anidb.md` ("Plain HTTP") and stated in the plugin's SENDS text, so this is already public. A record fetched without TLS can be changed on the path, so the enrichment it gives can't be trusted as AniDB's. The plugin is off by default behind Account consent. Accepting the trade would be the owner's alone (README §3); the runner chose a fix instead. **Fix:** scope AniDB claims to the fields the https dump can corroborate, decided at the fix slice's step 0. |
| S3-07 | important | held | importers (also surface 4) | held until a release with the fix (§5) |
| S3-08 | important | held | consent | held until a release with the fix (§5) |
| S3-19 | important | open; fix slice to follow | importers, settings | **Settings import applies danger-tagged and path fields without the app's own confirmation.** `crates/lodestar/src/settings/portable.rs` applies `x-danger: privacy` and `security` fields (`logging.data`, the log kinds and their timers, `insights.query_logging`) and path fields (`logging.file_folder`; `watch.folder` with `after = delete`) as a `PATCH` would. The CLI's `settings set` refuses those fields because they need the app's own confirmation (`crates/lodestar/src/cli/settings.rs`). It needs a session, same-origin, a dry-run diff, and an admin who imports a crafted file. `ImportChange` carries no danger flag, so an import screen can't warn without the schema. **Fix:** mark danger fields in the import plan and require the same confirmation as the settings screen. |
| S3-20 | important | open: owner decision (exemption from §18.7) or a fix | importers, egress | **The bitmagnet importer's PostgreSQL connection doesn't go through egress.** `crates/sources-importers/src/bitmagnet/conn.rs` connects straight to the host the user typed, while §18.7 says every external connection goes through the plugin's egress setting. A remote bitmagnet host sees the machine's own address. **Fix:** route the connection through egress, or an owner decision on whether CLI importers to a user-typed host are exempt from §18.7. |
| S3-09 | polish | backlog | IRC sources | **IRC nick comparison ignores the server's CASEMAPPING.** `irc_eq` (`crates/sources-irc/src/line.rs`) always folds RFC 1459 case (`[]\~` to `{}|^`), and nothing reads `005 CASEMAPPING`. On a network using `ascii`, two nicks that fold together are different users. **Fix:** honour the server's CASEMAPPING, or compare nicks in ASCII case only. |
| S3-10 | polish | backlog | IRC sources | **A host match alone isn't proof of identity on every network.** On IRC networks that let users set their own virtual host, a sender's host can be chosen by that user. **Fix:** IRC-2's help text says which networks' host checks can be relied on; definitions for other networks also require channel status (voice or op). |
| S3-11 | polish | backlog | IRC sources | **A plaintext IRC connection is allowed when it carries no credentials.** `crates/sources-irc/src/client.rs` allows `Transport::Plaintext` whenever no secret is configured, which is right for credentials. A network attacker on such a connection can still inject any line. **Fix:** IRC-2 and IRC-3 refuse plaintext for `private_source` definitions, or warn. |
| S3-12 | polish | backlog | IRC sources | **One shared event queue for all IRC traffic.** `client.rs` drops events when its 256-entry queue is full, with no priority for channel messages. Users flooding the bot with private messages or notices, within the server's own flood limits, can push channel lines out. The drops are counted. **Fix:** drop non-channel traffic before it's queued, or give channel messages their own queue. |
| S3-13 | polish | backlog | plugin egress | **Two redirect-following helpers with different rules.** `sources::egress::send_following` (`crates/sources/src/egress.rs`) follows 301 to 303 as well as 307 and 308, and allows 5 hops (`MAX_REDIRECTS`), where `net::send_following` (`crates/integrations/src/net.rs`) follows 307 and 308 only, with 3. The sources one has no production caller, and the endpoint list still bounds every hop. **Fix:** one redirect policy and one hop limit for both. |
| S3-14 | polish | backlog | plugin egress | **NAT64 network-specific prefixes aren't decoded.** `embedded_v4` (`crates/integrations/src/net.rs`) decodes the IPv4-mapped, IPv4-compatible, `64:ff9b::/96`, `64:ff9b:1::/96` and 6to4 forms only. On an IPv6-only host behind a NAT64 that uses an operator prefix (RFC 6052 NSP, RFC 8781 PREF64), an AAAA answer of `<NSP>::<private IPv4>` counts as public. It matters only when the translator sits on the user's own network. **Fix:** learn PREF64 where the system provides it, or state the limit. |
| S3-15 | polish | backlog | feeds | **Fuzz coverage gaps.** No target covers `nostr_sig::parse_signed`, `verify` or `event_signed` (the Nostr target calls `nostr::parse`, `release` and `event_id`, not the signature functions), the indexer manager's Usenet GUID handling (`prowlarr::usenet_page`, `to_usenet`, `usenet_guid`), or archive.org's `parse_cursor` (plugin state, not network input). **Fix:** add targets for the first two. |
| S3-16 | polish | backlog | feeds | **Nostr keeps claimed trackers after a shape check only.** `tracker_ok` (`crates/sources-feeds/src/nostr.rs`) accepts any host, `wss`, LAN and loopback included. The pipeline later drops every claimed tracker that `public_tracker_url` doesn't return unchanged (`docs/decisions/2026-11-05-X-claim-trackers.md`), and nothing dials claimed trackers. The other paths filter at intake. **Fix:** NOS-3 applies `public_tracker_url` in the parser too. |
| S3-17 | polish | backlog | feeds | **Nostr `created_at` has no range check.** Any `u64` is accepted, while the RSS, Torznab and archive.org paths clamp dates between `MIN_PUBLISHED` and one day ahead. **Fix:** NOS-3 clamps it the same way before it becomes a published time. |
| S3-18 | polish | backlog | feeds | **The indexer manager's concurrent pages aren't under one memory budget.** Up to 8 pages (`MAX_AGENTS`) of up to 16 MiB each (`http::MAX_BODY`) can be buffered at once, about 128 MiB transient, from the user's own manager. Each part is capped. **Fix:** charge buffered pages to the parse pool's budget. |
| S3-21 | polish | backlog | importers | **No free-space floor during a bitmagnet import whose row count is unknown.** The space check (`crates/lodestar/src/cli/import.rs`) uses PostgreSQL's `reltuples` and is skipped when the table was never analysed. The job then stops as `store_error` on `SQLITE_FULL`, after other users of the volume may have suffered. **Fix:** check free space per batch against a floor. |

## 5. Cross-surface notes
- **S3-07** also belongs to M8-SEC-4 (the content-safety intake).
- **A public sighting clears `private_source`.** `crates/sources/src/pool.rs` (`e.private &= d.found.private_source`) follows the spec (architecture §16: "A public sighting of the same key makes it public"): a key any public source reports is public. A public source that already knows a private torrent's hash can therefore make it public, and DHT lookups and torrent-cache lookups follow. It needs knowledge of the hash, and it doesn't touch other items. Recorded for the owner's awareness, not as a finding.
- **Tracked in IRC-2's brief** (`runner/slices.yaml`, runner records r17 and r18), not given new ids:
  - the default NickServ target;
  - an untrusted announce definition's `torrent-url` host, and binding the passkey to it;
  - outgoing lines held back while PONGs are owed.
- **For IRC-2's wiring:**
  - pass the plugin's own kill switch from `PluginEgress` (the crate takes it as an `Option`);
  - never log raw server lines (`Events` carries numerics and notices as sent).
- **Not wired into the binary at this head:** the Nostr and Lemmy parsers (NOS-3, LEM-1) and the IRC client (IRC-2, IRC-3, moved to 1.1). Their subscription, pagination and wiring behaviour is reviewed when those slices land.
