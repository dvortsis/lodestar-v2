# G-cr-qual-4: the 36-hour run that qualified 1.0's crawler settings

**PASS** on 2026-12-30, by the tool's own verdict. One crawl on testerbox, through the VPN, from an empty library, with the preset `balanced` and its switches set one by one. The run sheet is `docs/operations/crawler-qual/README.md`.

| Line | Limit | Measured |
|---|---|---|
| New searchable torrents, 24 h mean | at least 100 a minute | 126.5 |
| New searchable torrents, slowest hour | at least 70 a minute | 114.5 |
| Discovery to searchable, in a backlog: half | within 120 s | 30 s |
| Discovery to searchable, without a backlog: 95 % | within 600 s | not exercised: there was always a backlog |
| Memory slope over hours 12 to 36, upper bound | at most 2.0 MiB an hour | 0.94 |

- **Judged hours:** from 2026-12-29T06:17:26Z to 2026-12-30T06:17:35Z, after an hour of warm-up. The crawl then went on for 12 hours, for memory only, and ended at about 2026-12-30T18:20Z.
- **The image (Q):** `sha256:40027ce8b577bcc0e51991b8ad763149ed50a4c1133e797dfd9a89874ee375b4`, built from commit `69618c90d7d6ececc7efc10bd59f0d8bc55a4e77`. The tools were from the same commit.
- **Lodestar's own memory** peaked at 525.4 MiB.
- **Both leak tests passed,** the VPN never paused, and none of the 2,218 health checks failed.
- **The run's log** had these lines, each `ok`, and no `fail`: `preflight`, `leak1`, `guard_held`, `lodestar_healthy`, `setup_done`, `crawler_running`, `crawling`, `watch`, `lodestar_stopped`, `guard_released`, `leak2`.

**The files:** `verdict.md` and `verdict.json` as the tool wrote them, the second with line breaks added. They reached the repository through the session's report. That report first gave a wrong `window_end_utc` and corrected it; the file here has the corrected value. The raw readings stay on testerbox.
