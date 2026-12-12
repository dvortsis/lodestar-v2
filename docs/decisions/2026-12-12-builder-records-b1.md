# Builder records b1 decisions (#1435)

Records kept by the Duet builder, which runs the build under `docs/owner-decisions.md` §2.106.

- **The owner's 2026-12-12 answer is recorded as §2.108.** A second Windows-only `unsafe` call reads the network settings the VPN guard depends on (#1425), with a guide warning while it's built (#1424).
- **`docs/decisions/2026-11-22-X-narrow-states.md`, last bullet, is out of date.** Since DR-a-03 the Logs buttons first enable while hidden, so that fade no longer happens. The fade the axe check could catch at 390 px is the list restarting after the filter chip is clicked; #1433 waits for that restart. This file supersedes that bullet.
- **Runner calls to flag to the owner (§2.19, §2.26), made by the builder as acting runner on 2026-12-11 and 2026-12-12:**
  - Unraid's template validator refuses the DHT interface variable on a main template whatever its value, not only when blank (#1416).
  - A crawl node-id reset also drops the saved address and nodes (#1418).
  - X-vpn-logs: its owns widened, and the `eventNamesLimits.dht` budget went from 1,216 to 1,408 B (#1423).
  - 'Search results (lazy)' size limit: 45,286 to 45,489 B for the pattern-search message (#1422), then 45,524 B (#1428) and 45,590 B (#1429).
  - 'Facet rail (lazy)' size limit: 20,669 to 20,704 B (#1428), 20,717 B (#1429), 20,775 B (#1430), 20,843 B (#1432) and 20,848 B (#1434, open; the call applies when it merges). Each fixes how Search and its filter counts behave when a search or its counts are refused or fail.
  - #1425 (open; these apply when it merges): its owns widened to carry the new VPN-down reason through the API and the web app; the Insights overview limit goes to 49,920 B; and its rule (weak-host send or forwarding on any connected interface of each address family the crawl uses) can keep the crawl paused on Windows PCs that share their connection or run some virtual switches, until the setting is off.
  - #1428: with pattern searches off, the filter rail shows no banner of its own; the results banner explains it.
