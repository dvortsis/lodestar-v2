# 1.0 security review 7: integrations, log redaction, metrics and privacy

The method is [`README.md`](README.md). Blocking and important findings are held (§5): this page names only their id, severity, surface and status. Their detail is with the runner.

## 1. Head
- **Commit reviewed:** `58d9534c48079fd2544505188d1c5a131b9a9544` (`main`).
- **Date:** 2026-12-05 (UTC). The review started at 11:17Z.
- **Slice:** M8-SEC-7.

## 2. Threat model
- **Assets:**
  - download-client, notification and webhook credentials, sealed at rest;
  - the admin session, API keys, feed tokens and the first-run setup token;
  - the user's searches, saved searches, and the torrent names, hashes and paths Lodestar finds;
  - tracker passkeys and feed URLs;
  - hosts on the user's LAN, reachable through integration URLs;
  - the "no telemetry, ever" and "offline by default" promises, and "no torrent details in logs by default".
- **Attackers:**
  - a client on the LAN without a login (the webhook receiver, `/metrics`, feeds);
  - a logged-in client, API-key holder or feed-token holder reaching admin-only logs, settings or export;
  - a hostile or compromised download client, notification endpoint, SMTP server, webhook sender or update server: oversized, slow, redirecting or malformed replies;
  - a network attacker on the path to any of them;
  - third-party crate messages that carry URLs or secrets into the log;
  - anyone the user shares a log archive, diagnostics text, settings export or metrics scrape with;
  - a hostile worker or companion, as a log source.
- **Entry points:**
  - **Download clients:** `crates/integrations/src/clients/*` (qBittorrent, Transmission, Deluge, rTorrent, aria2, SABnzbd, NZBGet, usenet, magnet), with `secret.rs`, `tls.rs`, `net.rs` and `net/*`; `POST /send`, `POST /settings/test` and the `download_clients` source plugin.
  - **Notifications and outputs:** `crates/integrations/src/notify/*` (email, Discord, ntfy, webhook, RSS, text), `torznab.rs`; `/digest/preview`, the alert routes, `GET /feeds/{id}` and export.
  - **Inbound webhooks:** `POST /webhooks/{integration}` and the token routes.
  - **Settings:** `crates/api/src/settings*`, `crates/lodestar/src/settings/*`: how secrets are sealed, redacted, kept across edits, exported and imported.
  - **Logging:** `crates/log` (wrappers, kinds, the URL scrubber), `crates/lodestar/src/logging/*` (layer, ring, file, history, downloads, archive, references, deadlines), the `/logs*` routes, `request_log.rs`, `error.rs`, the log lint (`.github/scripts/log_lint.py`).
  - **Log sources outside the process:** workers (`crates/cluster`, `crates/lodestar/src/cluster`, `worker`) and companions (`crates/companions` and the companion routes).
  - **Metrics:** `/metrics` (`crates/lodestar/src/http.rs`, `metrics.rs`) and every series registered elsewhere.
  - **Privacy:** every outbound client in first-party code; the update check (`crates/lodestar/src/update`, `/updates*`); diagnostics (`/system`, the About screen); query logging; the web UI's third-party requests, browser storage and Referrer-Policy.
- **Trust boundaries:**
  - inbound HTTP into the webhook, feed and metrics handlers;
  - replies from clients, notifiers and SMTP servers into the integrations parsers;
  - user-entered integration URLs into the outbound connector (SSRF, redirects, TLS);
  - untyped strings (errors, third-party messages, companion output) into log sinks;
  - the sealed store into settings responses and exports;
  - log files into downloads, archives and `redact=true`.

## 3. What was checked
- **Hand reads.** Four fresh Opus reviewers each read one part of the surface. Each was given the code and the spec sections, not anyone's view of the code:
  1. download clients, credential sealing, TLS and the outbound connector, and the settings routes;
  2. notifications, digests, alerts and feeds, inbound webhooks and export;
  3. log redaction end to end, log sources outside the process, and the setup token;
  4. metrics and privacy, including the web UI.

  This session then checked every held finding against the code itself.
- **Checks at each entry point:**
  - bounds on sizes, counts, depth and time;
  - authentication on every route, error paths included;
  - secrets in logs, responses, errors, exports and metrics;
  - TLS verification, redirect policy and credential headers across redirects;
  - SSRF through user-entered URLs;
  - failing closed.
- **Entry points read against those checks:** each one below was read by hand against the checks above and the privacy rules in the spec. Findings, if any, are in §4.
  - download clients and the outbound connector;
  - credential sealing and the settings routes, export and import included;
  - notifications, digests, alerts and feeds;
  - the *arr webhook receiver and its authentication;
  - export;
  - the log pipeline, its outputs and the `/logs*` routes;
  - the log lint;
  - workers and companions as log sources;
  - the panic hook;
  - every path that could carry the first-run setup token;
  - `/metrics` and every series and label;
  - every outbound request in first-party code, and the setting that gates it;
  - the update check;
  - diagnostics (`/system` and the About screen's copyable text);
  - support bundles: Lodestar has none in this version (the About screen says "Download diagnostics isn't available in this version"); the log archive is covered with the log routes;
  - query logging and search history;
  - the web UI: third-party requests, browser storage and Referrer-Policy.
- **Known and not re-reported:** the log-redaction finding fixed by #1311 (LOGSCRUB-08).
- **`/security-review`:** it ran as the supplementary pass on a local scratch branch, which was never pushed. That branch's diff added the surface's main paths (158 files, about 68k lines) to an empty base.
  - The skill's preamble needs `origin/HEAD`, which the shallow clone doesn't have, so the pass applied the skill's method by hand to that diff.
  - It reported no finding at the skill's bar.
  - It skimmed the larger files rather than reading them line by line. The hand reads cover them.
- **Tests re-run at the head:**
  - `cargo test -p lodestar-integrations -p lodestar-log`: 469 passed, 0 failed.
  - `cargo test -p lodestar-api --test alerts --test export --test export_bitmagnet --test logs --test settings_test --test settings_test_busy --test webhooks`: 73 passed, 0 failed, 1 ignored.
  - `cargo test -p lodestar --test log_canary`: 6 passed, 0 failed.
- **Fuzzing:** the surface has no fuzz target.

## 4. Findings

The Surface column names the part of this review's surface a finding is in.

| Id | Severity | Status | Surface | Summary |
|---|---|---|---|---|
| S7-01 | important | fixed on main, held | integrations, notifications | held until a release with the fix (§5) |
| S7-02 | important | fixed on main, held | integrations, download clients | held until a release with the fix (§5) |
| S7-03 | important | fixed on main, held | integrations, download clients | held until a release with the fix (§5) |
| S7-04 | important | fixed on main, held | integrations, download clients | held until a release with the fix (§5) |
| S7-05 | important | fixed on main, held | companions, logs | held until a release with the fix (§5) |
| S7-06 | important | fixed on main, held | logging | held until a release with the fix (§5) |
| S7-15 | important | fixed on main, held | integrations, download clients | held until a release with the fix (§5); found on 2026-12-14 (runner records r54) |
| S7-07 | polish | backlog | metrics | **`/metrics` shows which sources are on.** `/metrics` is open without a login by design (architecture §16, the M2 API and auth decisions: "`/healthz` and `/metrics` (no torrent names) stay open"), and the default bind is `0.0.0.0:8090`. Any LAN client can read which source and enrichment plugins are enabled (`source_up{source=…}`, `source_egress_*{plugin=…}`), the crawl interface's up state and drop count, cluster state and torrent counts. No label carries a name, hash, path, URL, address or secret, so no guarantee is broken. **Fix:** an owner decision on an optional setting that puts `/metrics` behind a session or API key, or a note in the user guide's security page. |
| S7-08 | polish | backlog | notifications | **The channels' privacy mask is narrower than the feed's.** `NotificationItem` carries only `private_source` (`notify/mod.rs`, `shareable_items` and `withheld`), while the RSS feed leaves out every `flags::PRIVACY` bit (`alerts.rs`, per `docs/decisions/2026-11-12-UP-0.md`). Nothing sends alerts on a channel yet (`route_alerts` has no reader), and §18.7 names only `private_source`. **Fix:** whoever wires alert delivery sets `private_source` from `flags::PRIVACY`, or records a decision that channels follow the export rule. |
| S7-09 | polish | backlog | logging | **About a second of lines after a data kind's deadline.** `Sink::record` (`logging/mod.rs`) renders the file and console copies with the applied masks. The deadline follower re-applies at whole seconds plus 50 ms (`settings/log.rs`). A line written in that window keeps the expired kind in the file, and in the console when it is set to "same as the file". The live log and history apply the mask at read time, so they hide it. **Fix:** check the deadline against the clock in `record`, or round the follower's wake-up down. |
| S7-10 | polish | backlog | logging | **A missing log index means "no details".** `logging/files.rs` treats a missing `index.json` as readable with no flags, and the writer saves the flags best effort (`file.rs`). If the index is lost, `GET /logs/files/{name}` and `archive.zip` default to unredacted, and "delete files with details" skips those files. An unreadable index already fails closed. Only local access or a failing disk can cause it. **Fix:** treat a missing index as "may contain details" for files that predate it, or keep the flag in each file's header. |
| S7-11 | polish | backlog | logging | **Third-party lines have no length cap in the console and file.** Only the ring, stream and history cut entries to 16 KiB (`entry.rs` `MAX_ENTRY`). Third-party crates are capped at warnings, and their lines are scrubbed of URLs and hash-like runs. **Fix:** apply the same cap to every output. |
| S7-12 | polish | backlog | logging, CI | **The log lint scans only `crates/*/src`.** `bench/src` is linked into the release binary through the default `fixture` feature, but `log_lint.py` doesn't scan it. It has no `tracing` use today. About 170 `println!`/`eprintln!` calls in non-test code (pre-logging, CLI and supervisor console paths) aren't checked either; none prints torrent data or secrets. **Fix:** widen the lint's scope to cover `bench/src` and console prints in non-test code. |

## 5. Cross-surface notes
- **S7-05** also belongs to M8-SEC-6 (the companion manager).
