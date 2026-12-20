# X-notify-docs decisions

The user guide covers notifications and the digest (X-notify-dispatch parts 1–3, #1565, #1572, #1580), and what `TZ` sets. The runner approved the outline at step 0 (2026-12-20) with the amendments below.

## What changed
- **New section 5.4, "Get alerts and the digest"** (chapter 5). It covers:
  - setting up a channel, with **Send test**;
  - signing webhook messages;
  - the routes for alerts, updates and health;
  - creating an alert from a search;
  - what each message holds;
  - turning on and previewing the digest.
  Every label is the app's (the settings, alerts and digest-preview messages), and every behaviour is read from the code: the dispatcher, the senders, the health thresholds and the digest schedule.
- **`TZ`** (section 2.2, appendix B): it sets the digest hour and the install window's time zone, and log timestamps stay UTC.
  - The guide says only what the code shows: an unknown zone means UTC (`update::window::local_zone`).
  - Whether the image resolves `TZ=Europe/Berlin` is the runner's separate check, **X-tz-image-check**.
  - The guide doesn't claim the zone is shown anywhere, because no screen shows it.
- **Section 3.4 (runner amendment):** "Download diagnostics" was planned and doesn't exist. The guide now names the shipped **Copy diagnostics** (Settings → About, after **Show diagnostics**) and lists what it holds, from `diagnosticsText`. It holds no logs, so reading a log before sharing it stays.
- **Appendix B:**
  - the three **Notify me** rows lose "(not active yet)" and say what each sends;
  - the install window row says "the zone in **TZ**" for containers;
  - a new table lists the routes and the digest settings. These are app-only: no `config.toml` key or variable.
- **Glossary:** digest, notification channel, webhook signing secret.
- **"What leaves your server" (runner amendment):** plain, with the safe choice recommended. Secrets are "kept secret and never shown again", with no more about sealing.

## Screenshots
- Two new shots in `web/e2e/docs/shots.docs.ts`, captured with `npm run docs:shots` (Riverstone light, frozen clock):
  - `settings-notifications.png`: Settings → Notifications, with the routes outlined;
  - `settings-insights-digest.png`: the Digest group, outlined, with its preview open.
- Their values are the server's own settings goldens, with ntfy saved and the digest on. The preview text has the digest's shape and names no torrent.

## Gates
- `lint_docs.py` comes from `dvortsis/skills` at its current head. The pinned `6556c8b` can't be fetched any more.
- At that head, lint numbers figures inside list items, and figures after a pending-shot caption, differently from `docs_tool.py sync`.
  - That gives 7 FAILs that `main` already has, plus 2 more in chapter 5, where Figure 5.5 is a pending shot.
  - `sync --check` passes, and sync's numbering is kept.
- `docs/setup.facts.md` isn't regenerated. The current `discover.py` rewrites most of it, and nothing in it changed for this slice.

## The runner's review of #1592
- **Newer than v0.5.1:** section 5.4, its learning-objective and takeaway bullets, and the Copy diagnostics bullet are marked. The `TZ` text says the digest hour is newer, while the install window applies to v0.5.1 too. Advice to read any log before posting it stays, for every version.
- **Windows uses UTC:** said plainly in 5.4, its takeaway and appendix B.
- **Email login:** **Mail user** and **Mail password**, with an app password for Gmail and similar.
- **Preview shot:** the mock now has the real digest's shape (`crates/api/src/digest.rs`): its Period line, Funnel and Top movers, with numbers consistent with the top bar.
- **Glossary:** the Digest entry says it isn't the image digest in chapter 8, which explains the remaining `GLOSSARY_LINK` warning in place.

## Fresh review (before the PR)
It found no blockers. Fixed:
- the digest "holds numbers and content types", not "counts only";
- the private-network switches (webhook too) are named, and said to sit under **Advanced**;
- the 3-minute stall grace after a start or resume is mentioned;
- the rolled-back case is in appendix B's failure row;
- the diagnostics list says "such as";
- both shots wait for the live status pill, so they no longer show "Connecting…".

## Follow-ups for the runner
- **Stale packaging text** contradicts section 2.2. It's outside this slice:
  - the Unraid templates' `TZ` description says "Time zone for log timestamps" (`packaging/unraid/*.xml`);
  - `docker-compose.yml` and `packaging/docker/README.md` say log timestamps are UTC as if `TZ` did nothing else.
- **Windows time zone, to check.** jiff is built with `tz-system` and `tzdb-zoneinfo` only, with no bundled database (`crates/lodestar/Cargo.toml`). Windows has no zoneinfo directory, so `local_zone()` may always give UTC there. That would put the digest hour and the install window in UTC.
  - The guide says only "in a container, UTC unless you set `TZ`", and makes no claim about Windows.
  - **Runner, 2026-12-20:** Windows does use UTC, and the code fix is its own slice. The guide now says plainly that the digest hour and the install window are in UTC on Windows (section 5.4, its takeaway, appendix B).
  - Left for that slice, because they predate this one: `04-install-on-windows-and-linux.md` (the settings table's and the bullet's "PC's local time"), and the glossary's "Install window" entry.
