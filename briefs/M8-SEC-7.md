# M8-SEC-7: security review of integrations, log redaction, metrics and privacy

Runner brief, 2026-12-05. Opus, read-only review. Follow the method in `docs/security/v1/README.md` exactly.

- **Branch:** `slice/M8-SEC-7`, from current main.
- **PR title:** `M8-SEC-7: Security review: integrations, log redaction, metrics, privacy`.
- **Owns:** `docs/security/v1/7-integrations-privacy.md` and `docs/decisions/*-M8-SEC-7.md` only. No code, test or workflow changes (README §2 step 3).
- **Spec:**
  - architecture §8 and §18.9;
  - the owner's privacy decisions in `docs/owner-decisions.md`: no telemetry, and torrent details off by default;
  - `docs/metrics.md`;
  - `docs/security/v1/README.md`.

## Scope
- **Integrations:**
  - download clients (qBittorrent, Transmission, Deluge and the others): their credentials, how they are stored and sealed, what each request sends, TLS and redirects, and what a hostile client can answer;
  - the *arr webhooks and their authentication;
  - notifications and digests (every channel), and alerts;
  - export.
- **Log redaction:** the scrubber, `crates/log`, where it is applied and where it isn't, the history view, and third-party messages.
  - A fix for a held log-redaction finding is open (#1311). Take its finding as known and don't re-report what it fixes. Anything beyond it is new.
- **Metrics:** what `/metrics` exposes, its labels, its authentication, and whether any label can carry a secret, a user's query or a torrent detail.
- **Privacy:**
  - no telemetry, and every outbound request has a stated purpose;
  - torrent details off by default;
  - update checks off until turned on;
  - what the logs, metrics and support bundles hold about a user's searches and data.
- **The README's §1 rule applies:** a finding in another surface is still recorded, with the surface it belongs to.

## Step 0
Send the runner (by message) your threat model (README §2 step 4), the list of entry points you'll read and the pinned head. Wait for the runner's go.

## Holding findings
- **Held findings:** blocking and important findings are held (README §5). Their detail goes to the runner by `send_message` only. The report carries only the id, the severity, the surface and the status.
- **Polish findings** go into the report in full.
- **Never anywhere public:** no held detail in any file, commit, PR, review or comment.

## Rules
- **Pin the head:** pin the full head at the top of the report, and re-run any test you rely on at that head.
- **No CPU load tests 06:00Z–15:00Z.**
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
