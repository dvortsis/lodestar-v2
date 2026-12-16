# G-import-10M decisions, R3b results (#1516)

This is the fourth PR for G-import-10M: testerbox's R3b results (`docs/operations/imports/pilots/10m/README.md`, "Results (R3b)"), and the runner's calls on the gate that follow from them. It extends `2026-12-16-G-import-10M-r3b.md`. No product or driver code.

## How R3b's figures are reported
- **R3 stays the gate's record** (runner). R3b's figures are diagnostics that classify R3's three search rows.
- **The aggregates are committed verbatim in content** (`results/r3b-run10m.json`, printed in the driver's own format, `withheld` 0, no 40-hex strings and no paths), with a run record (`results/r3b-run.json`). The binary hash and image id are abbreviated, as for R3 (runner).
- **Re-running `classify` on the relayed phases gives the reported verdicts,** so the committed figures and the classification agree.
- **Step 4 ran as a `systemd-run` unit,** not in the foreground the sheet asks for, so that no tool's time limit applied. The report doesn't say how the exit code was captured or what limits the unit set; the run shows nothing amiss (exit 0, `withheld` 0, an empty `run.err`, every phase sampled).
- **The binary was rebuilt at `3a1e538b`** (runner): step 3's paths check failed on 20 companion-code files. Nothing under search, store or import changed. Its import figures are a second sample beside R3's (end to end 3,143.3/s against 3,129.1/s), not a replacement.

## The classification (the rule fixed before the run)
- **Keyword p95 at 1 client: disk.** Cold 30.8 ms, with 8.315 major faults and about 945 KB read a query. Warm 8.8 ms, with none.
- **Keyword p95 at 4 clients: cpu.** Warm 57.7 ms with no faults, reads or iowait. The machine was 93.8 % busy, 97.5 % of that the server (3.64 cores).
- **File-clause p95 at 4 clients: cpu.** Warm 230.9 ms, on the same evidence. It was 214.2 ms cold: warming didn't help it.
- **The client at nice 10 changed nothing** (59.6 and 237.4 ms against 57.7 and 230.9), so the client's share of the cores isn't the cause.

## The runner's calls (owner-decisions §2.26; r61's SATA rule)
- **Keyword p95 at 1 client is "fail on SATA", and doesn't count against the gate** (runner). Warm it's 8.8 ms with no major faults; the miss is the cold page cache on a SATA disk.
- **Keyword p95 at 4 clients (57.7 ms warm) and the file clause at 4 clients (230.9 ms warm) are CPU-bound, and count as they stand** (runner).
- **G-import-10M is not passed on search** (runner). Its import, size, memory, cold-start, restore and removal rows pass as R3 recorded them.
- **Next** (runner): a search CPU slice, which the runner launches. It looks at the file clause's CPU cost, and at fairness between concurrent queries on 4 cores, since one file query can take all four search threads (`SEARCH_THREADS`) while keyword queries wait. Then a re-measure on testerbox with the R3b driver's warm phases. The gate stays open until then.
- **A miss goes to the owner** (build-plan §0.6). The runner carries these calls to the owner.

## Also from R3b
- **Insights:** with every phase on a fresh server, the 4-client p95 with an Insights round every second was +0.8 % warm (+1.3 % cold), within +≤ 5 %. In this PR's reading, that settles R3's caveat that its −8.2 % ran on a warmer cache.

## Watch items for G-import-50M (runner)
- R3's items stand: memory peaks mostly file-backed, the 82 % no-file-list mix, and search throughput from 1M to 10M.
- **Added:** the file clause's 4-client median is 2.8 times its 1-client median (148.3 against 52.7 ms warm). That's contention, and it grows with the share of torrents that have file lists.
