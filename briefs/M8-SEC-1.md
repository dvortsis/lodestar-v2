# M8-SEC-1: security review of the network parsers and the crawler

Runner brief, 2026-12-13. Opus, read-only review. Follow the method in `docs/security/v1/README.md` exactly.

- **Who decided:** the owner gave orchestration back to the runner (2026-12-13). Under owner-decisions §2.107 (item 66), this review no longer waits on the crawler gate. It reviews main as it stands. CR-COMB's defaults change gets a delta review before G-v1-crawler.
- **Branch:** `slice/M8-SEC-1`, from current main.
- **PR title (exact):** `M8-SEC-1: Security review: network parsers and the crawler`
- **Owns:** `docs/security/v1/1-network.md` and `docs/decisions/*-M8-SEC-1.md` only. No code, test or workflow changes (README §2 step 3).
- **Spec:** architecture §5, §6 and §17; `docs/security/v1/README.md`; the slices.yaml entry.

## Scope
- **Parsers of untrusted input:** bencode, KRPC, metainfo, the peer wire (BEP 3/9/10), MSE, uTP, and the release-name parser where crawled names reach it.
- **The DHT crawler:** routing table, admission, sampling, hint and lookup paths, rate limits, and resource caps under hostile peers (memory, sockets, CPU).
- **The fetch path to the store:** what a hostile peer can make the store or index do.
- **Fuzzing:**
  - every `cargo fuzz` target on main (the entry says 58; count them yourself), for an hour each;
  - run them in parallel up to the container's cores;
  - report each target's run time, executions and any crash. A crash is a finding.
  - The owner cancelled the night-hours rule for CPU load on 2026-12-13 (§2.109), so fuzzing may run at any hour.
  - At step 0, say how many you'll run at once and the expected total time. If an hour each doesn't fit, propose a split and wait for the runner's ruling.
- **The README's §1 rule applies:** a finding in another surface is still recorded, with the surface it belongs to.

## Step 0
Send the runner (by message): your threat model (README §2 step 4), the entry points you'll read, the fuzz plan, and the pinned head. Wait for the runner's `go`.

## Holding findings
- **Held findings:** blocking and important findings are held (README §5). Their detail goes to the runner by `send_message` only. The report carries only the id, the severity, the surface and the status.
- **Polish findings** go into the report in full.
- **Never anywhere public:** no held detail in any file, commit, PR, review or comment.

## Rules
- **Pin the head:** pin the full head at the top of the report, and re-run any test you rely on at that head.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
