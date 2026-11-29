# M8-SEC-5: security review of the update engine, signing, key chain, CI and supply chain

Runner brief, 2026-11-29. Opus, read-only review. The method is `docs/security/v1/README.md`, followed exactly. Slot 2 (the runner's).

- **Branch:** `slice/M8-SEC-5` from current main. **PR title:** `M8-SEC-5: Security review: update engine, signing, key chain; workflows, runner, pinning, dependencies`.
- **Owns:** `docs/security/v1/5-update-ci-supply-chain.md` and `docs/decisions/*-M8-SEC-5.md` only. No code, test or workflow changes (README §2 step 3).
- **Spec:** architecture §12, owner-decisions §2.35, §2.90 and §2.95, `docs/security/v1/README.md`.

## Scope
- **The update engine:** check, download, verify, stage, install, rollback, skip and pause, on Linux, Docker and Windows (the SYSTEM helper and `crates/winfs`).
- **Signing and the key chain:** release and nightly signing, key storage and rotation, what a client trusts and how it pins it.
- **Every workflow:** its `permissions:`, secrets, triggers (`pull_request_target`, `workflow_run`, schedules, dispatch inputs), artifact and cache use, and what a fork PR can reach.
- **The self-hosted runner** and `status-connector-deploy`.
- **Pinning and dependencies:** action pins, `cargo` and `npm` lockfiles, `cargo deny` or `cargo audit` coverage, base images, and the build's reproducibility claims.
- The README's §1 rule applies: a finding in another surface is still recorded, with the surface it belongs to.

## Finding ids
Continue the S8 series from **S8-44** (M8-SEC-8 used S8-28 to S8-43), so no two findings share an id.

## Step 0
Send the runner (by message) your threat model (README §2 step 4) and the list of entry points, workflows and trust roots you'll read, with the pinned head. Wait for the go.

## Holding findings
- Blocking and important findings are held (README §5). Their detail goes to the runner by `send_message` only. The report carries only the id, the severity, the surface and the status.
- Polish findings go into the report in full.
- No held detail in any file, commit, PR, review or comment.

## Rules
- Pin the full head at the top of the report. Re-run any test you rely on at that head.
- No CPU load tests 06:00Z–15:00Z. Never trigger a workflow, touch a secret, or contact the self-hosted runner: read only.
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
