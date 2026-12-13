# M8-SEC-2: security review of the API, search and the web UI

Runner brief, 2026-12-13. Opus, read-only review. Follow the method in `docs/security/v1/README.md` exactly.

- **Who decided:** the owner gave orchestration back to the runner (2026-12-13). Runner records r50 (audit F-006): WK-G is no longer a dependency, so this review runs on current main.
  - The workers API stays in M8-SEC-6.
  - The Workers screen that lands with WK-G goes into G-v1-security's delta review to the RC.
- **Branch:** `slice/M8-SEC-2`, from current main.
- **PR title (exact):** `M8-SEC-2: Security review: API, auth, sessions, setup, outputs, query language, search and the web UI`
- **Owns:** `docs/security/v1/2-api-search-web.md` and `docs/decisions/*-M8-SEC-2.md` only. No code, test or workflow changes (README §2 step 3).
- **Spec:** architecture §8, §9, §10 and §18.6; `docs/security/v1/README.md`; the slices.yaml entry.

## Scope
- **API, auth and sessions:**
  - authentication;
  - sessions and cookies;
  - CSRF;
  - API keys and feed tokens;
  - setup and the setup token;
  - password changes;
  - the admin password on safety-weakening changes (§20.11);
  - rate limits.
- **Outputs:**
  - Torznab, RSS and export;
  - what each one leaks;
  - how each one authenticates.
- **The query language and search:**
  - the tokenizer;
  - the release-name parser;
  - regex and trigram cost (RX-2's query bar);
  - denial of service through query cost, which is in scope;
  - counts and pagination.
- **The web UI:**
  - its headers (CSP and the others);
  - how untrusted torrent names and metadata are rendered;
  - client-side storage;
  - the service worker, if any.
- **Already known:** take the held findings that already have a merged or open fix as known (the runner sends the list at step 0). Anything beyond them is new.
- **The README's §1 rule applies:** a finding in another surface is still recorded, with the surface it belongs to.

## Step 0
Send the runner (by message):
- your threat model (README §2 step 4);
- the entry points you'll read;
- the pinned head.

Wait for the runner's `go`.

## Holding findings
- **Held findings:** blocking and important findings are held (README §5). Their detail goes to the runner by `send_message` only. The report carries only the id, the severity, the surface and the status.
- **Polish findings** go into the report in full.
- **Never anywhere public:** no held detail in any file, commit, PR, review or comment.

## Rules
- **Pin the head:** pin the full head at the top of the report, and re-run any test you rely on at that head.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
