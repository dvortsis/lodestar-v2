# M8-SEC-8: security review of the store and host, packaging, and every unsafe block

Runner brief, 2026-11-29. Opus, read-only review. The method is `docs/security/v1/README.md`, followed exactly. Slot 2 (the runner's).

- **Branch:** `slice/M8-SEC-8` from current main. **PR title:** `M8-SEC-8: Security review: store and host, packaging, every unsafe block`.
- **Owns:** `docs/security/v1/8-store-host.md` and `docs/decisions/*-M8-SEC-8.md` only. No code, test or workflow changes (README §2 step 3).
- **Spec:** architecture §7 and §11, owner-decisions §2.17 and §2.90, `docs/security/v1/README.md`.

## Scope
- **The store:** files and permissions, the on-disk format, WAL and secure delete, snapshots, rollback, restore, import, the deletions journal, migrations.
- **The host:** data and config paths, file modes, the Windows service, the update journal's file moves, temporary files.
- **Packaging:** Docker, Unraid, WiX: the user, the mounts, the defaults.
- **Every `unsafe` block in the workspace,** each with its stated invariant checked. That includes the store's own blocks and the Windows `IP_UNICAST_IF` / `IPV6_UNICAST_IF` block that X-vpn-bind-win (#1199) added in `crates/network-policy`.
- The README's §1 rule applies: a finding in another surface is still recorded, with the surface it belongs to.

## Step 0
Send the runner (by message) your threat model (README §2 step 4) and the list of entry points and `unsafe` blocks you'll read, with the pinned head. Wait for the go.

## Holding findings
- Blocking and important findings are held (README §5). Their detail goes to the runner by `send_message` only. The report carries only the id, the severity, the surface and the status.
- Polish findings go into the report in full.
- No held detail in any file, commit, PR, review or comment.

## Rules
- Pin the full head at the top of the report. Re-run any test you rely on at that head.
- No CPU load tests 06:00Z–15:00Z. Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
