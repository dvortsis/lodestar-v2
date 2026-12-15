# X-systemd-netlink: The Linux service unit allows AF_NETLINK

Runner brief, 2026-12-15. Opus, core (a sandbox setting).

- **Branch:** `slice/X-systemd-netlink`, from current main.
- **PR title:** `X-systemd-netlink: The Linux service unit allows AF_NETLINK`.
- **Owns:** `packaging/systemd/**`, `docs/user/**`, `docs/decisions/*-X-systemd-netlink.md`.
- **One at a time with any slice that shares its owns.**

## The decision (owner-decisions §2.113, item 65)
`packaging/systemd/lodestar.service` restricts address families. Lodestar reads routing information over netlink for the VPN interface setting and qBittorrent's interface list, and that fails under the unit. Add `AF_NETLINK` to `RestrictAddressFamilies`, and nothing else. Raw packet sockets (`AF_PACKET`) stay refused.

## Work
1. The one-line unit change, with a comment saying what needs netlink.
2. A check that pins the unit's families: a test or CI step that reads the unit and fails if a family beyond the allowed list appears (or AF_NETLINK goes missing). Use the repo's existing test patterns; ask the runner if it needs a CI workflow file (that's outside the owns).
3. If the guide (`docs/user/**`) describes the unit's restrictions, update that line (the `user-docs` skill's gates apply). Otherwise leave the guide alone.
4. Decisions file: what changed and why, referencing §2.113.

## Step 0
Send the runner (by message): the files, the check you'll add and where it runs, and an estimate of changed lines. Wait for the runner's go.

## Rules
- Run the full pre-push list in CLAUDE.md. /security-review on the diff, and a fresh Opus self-review before the PR.
- Follow `.claude/skills/steward/SKILL.md` and `runner/standards.md`. The runner merges.
