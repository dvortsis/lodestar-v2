# M8-SEC-3: security review of sources, feeds, importers, plugin egress, credentials and consent

Runner brief, 2026-12-14. Opus, read-only review. Follow the method in `docs/security/v1/README.md` exactly.

- **Who decided:** the runner, building again on the owner's word (2026-12-13, "Continue as the orchestrator with up to 4 slots"). R-v1-cut waits on this review.
- **Branch:** `slice/M8-SEC-3`, from current main.
- **PR title (exact):** `M8-SEC-3: Security review: sources, feeds (Nostr and Lemmy included), importers, plugin egress, credentials, consent`
- **Owns:** `docs/security/v1/3-sources.md` and `docs/decisions/*-M8-SEC-3.md` only. No code, test or workflow changes (README §2 step 3).
- **Spec:** architecture §18; `docs/security/v1/README.md`; the slices.yaml entry.

## Scope
- **Sources and feeds:**
  - every source kind on main: RSS/Atom, tracker and site sources, Nostr, Lemmy and the rest;
  - Nostr and Lemmy are the merged parsers, which ship switched off. Review them as they are.
  - parsing of untrusted feed content;
  - fetch limits: size, time, redirects, decompression;
  - scheduling and backoff;
  - what a hostile source can make Lodestar do.
- **Importers:** every import path (files, other apps' databases or exports), and what an untrusted import file can do.
- **Plugin egress:**
  - what a plugin can reach on the network;
  - how egress is limited and checked, including the interface binding when it is set;
  - SSRF to the LAN, localhost and the metadata endpoint.
- **Source credentials:** how they are stored, sealed, logged, shown and sent, and that they only go to the host they belong to.
- **Consent:** the consent and first-run gates for sources and plugins, and every path that could switch a source on without the admin.
- **Content safety at intake:** how source items reach the filter. The filter itself is M8-SEC-4's; record anything found there under surface 4.
- **Already known:** take the held findings that already have a merged or open fix as known. The runner sends the list at step 0. Anything beyond them is new.
- **The README's §1 rule applies:** a finding in another surface is still recorded, with the surface it belongs to.

## Step 0
Send the runner, by message:
1. your threat model (README §2 step 4);
2. the entry points you'll read;
3. the pinned head.

Wait for the runner's `go`.

## Holding findings
- **Held findings:** blocking and important findings are held (README §5). Their detail goes to the runner by `send_message` only. The report carries only the id, the severity, the surface and the status.
- **Polish findings** go into the report in full.
- **Never anywhere public:** no held detail in any file, commit, commit body, PR, review or comment. A held branch whose history says too much is rebuilt, not force-pushed (`runner/standards.md` §5 item 9), so keep every commit body to the id-severity-surface level from the first commit.

## Rules
- **Pin the head:** pin the full head at the top of the report, and re-run any test you rely on at that head.
- **Hygiene:** message the runner before each push; every push waits for the runner's hygiene check.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
