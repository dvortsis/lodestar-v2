# M8-SEC-6: security review of the cluster, worker mode and the companion manager

Runner brief, 2026-12-15. Opus, read-only review. Follow the method in `docs/security/v1/README.md` exactly.

- **Branch:** `slice/M8-SEC-6`, from current main.
- **PR title:** `M8-SEC-6: Security review: cluster, worker mode, companion manager`.
- **Owns:** `docs/security/v1/6-cluster.md` and `docs/decisions/*-M8-SEC-6.md` only. No code, test or workflow changes (README §2 step 3).
- **Spec:** architecture §18.10 and §19; the worker and companion decisions in `docs/owner-decisions.md` and `docs/decisions/` (WK-*, CMP-*); `docs/security/v1/README.md`.

## Scope
- **Cluster and worker mode** (`crates/cluster`, the coordinator and worker paths in `crates/lodestar`, `crates/sources` and `crates/pipeline` that carry remote work):
  - enrolment, pairing and its tokens; how a worker proves itself and how the coordinator does; key and secret storage; revocation;
  - the wire between coordinator and worker: framing, limits, what a hostile worker or a hostile coordinator can send, replay, downgrade, TLS or its equivalent;
  - what a worker's results can make the coordinator store, index or serve, and how those results are marked and checked;
  - purge and isolation by worker; what a worker learns about the coordinator's data;
  - resource bounds under a misbehaving peer.
- **Companion manager** (`crates/companions` and its API and UI): what it starts, with which rights, from where; image or binary trust; arguments and environment; network exposure; updates; what a companion can reach.
- **The README's §1 rule applies:** a finding in another surface is still recorded, with the surface it belongs to.
- Findings already held or fixed under other ids are taken as known; don't re-report them. Ask the runner by message when unsure whether one is known.

## Step 0
Send the runner (by message) your threat model (README §2 step 4), the list of entry points you'll read and the pinned head. Wait for the runner's go.

## Holding findings
- **Held findings:** blocking and important findings are held (README §5). Their detail goes to the runner by `send_message` only. The report carries only the id, the severity, the surface and the status.
- **Polish findings** go into the report in full.
- **Never anywhere public:** no held detail in any file, commit, PR, review or comment.

## Rules
- **Pin the head:** pin the full head at the top of the report, and re-run any test you rely on at that head.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
