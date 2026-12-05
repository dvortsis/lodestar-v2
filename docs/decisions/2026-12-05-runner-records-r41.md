# runner-records-r41 decisions

The runner's records from the slices that landed or reached step 0 between r40 and the 2026-12-05T06:03Z review. The calls below are the runner's under `docs/owner-decisions.md` §2.19 and §2.26 and are flagged to the owner (the dashboard's "Runner calls flagged to you (2026-12-05, records r41)" note). No owner decision or owner-set number changes.

## New slices
- **X-sec-cr-sources is split in three; all three parts gate the 1.0 cut** and are in G-v1-security's dependencies. Part 1 (IMP-02) keeps the id and merged as #1300. Part 2 (PIPE-04) is X-sec-cr-sources-r2. Part 3 (SRC-07) is X-sec-cr-sources-r3, which waits for X-filter03-leftovers-3 because both change the store. Their detail is held (`docs/security/v1/README.md` §5) and goes to the session by message.
- **X-logscrub-fix-5 (Opus, core) gates the 1.0 cut** and joins G-v1-security's dependencies. LOGSCRUB-08 (important, log redaction) is a new finding from X-logscrub-fix-4's reviews; its detail is held.
- **X-flake-purge-queued (Opus, core)** fixes a test that failed once on Linux in code #1301 doesn't touch: it will wait for the condition with a deadline, never a fixed sleep.
- **Two fill-work slices for 1.0**, from the reviews of #1301 and #1300:
  - **X-search-gate-followups.** Facets, suggestions and the hidden count run under their time budgets but outside the search slots; Discover's `search_busy` reply has no `Retry-After`; the fuzzy scorer's build doesn't check the cancel token. It runs after the search slices that share its files.
  - **X-torrent-cache-reserve.** A file queued in the torrent cache holds its parse reserve longer than it needs, and shutdown can wait up to 30 s on it.

## Candidates, not yet sliced
- A way to reset a source's settings in Sources, so you can clear an address you entered yourself.
- With the native qBittorrent pin: the systemd unit's write access to a downloads folder outside the default, changing that folder on a qBittorrent that is already installed, and the known limit that a failed update with a new folder runs the old version against the new folder until its next restart. Changing the systemd unit's sandbox is a security default, so it gets the runner's design and a security review.
- A guided plan-and-confirm screen for companions, including handing Prowlarr over. For now this is a manual step.

## Flags for the owner (§2.19, §2.26)
- **Search answers `search_timeout` or `search_busy` (503)** when its 10 s budget or its 8 slots run out, and a search waits at most 2 s for a slot (X-crfix-search-api-r2). The lazily loaded "Search results" limit rises from 44.74 to 44.84 kB for the translated message; the Search Block limit stays at 600 B.
- **Three lazily loaded companions limits rise; the first view is unchanged** (X-crfix-companions-r2): Settings companions parts to 31.75 KB, the Sources companion chip and setup to 29.25 KB, and the wizard steps to 57.25 KB.
- **X-sec-cr-sources:** the runner made calls within its held detail, flagged by id. The runner gives the owner the specifics directly.
