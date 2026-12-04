# X-cr-round1-tunnel: Round-1 tunnels survive a PIA key removal without a container restart

Runner brief, 2026-12-04T00:40Z. Opus, core and security-sensitive (credentials, network isolation). Report to the runner (session_01EYhgh4JX3AmHzKXPjYCoUg) by message.

- **Branch:** `slice/X-cr-round1-tunnel` from current main. **PR title:** `X-cr-round1-tunnel: Round-1 tunnels survive a PIA key removal without a container restart`.
- **Owns (proposed; confirm in step 0):** `infra/pia-bridge/**`, any new round-1 tunnel helper under `infra/fleet/steps/vm/`, its tests, `docs/decisions/*-X-cr-round1-tunnel.md`, and this slice's own `runner/slices.yaml` entry and placement rule. `infra/fleet/steps/vm/round1-coordinator.py` and `docs/soak/runsheets/host-round1-runsheet.md` belong to X-cr-round1-day1-fixes until it merges: don't edit them before the runner says so.

## What happened on round 1 day 1 (2026-12-01, lodestar-host, three arms, each Lodestar in its own gluetun namespace)
- Each arm's `wg0.conf` came from `infra/pia-bridge/vm/pia-wireguard.sh` on 2026-11-30, about 15:00Z, one PIA region per arm.
- Arm A's tunnel lost its handshake from 07:20:11Z on Dec 1, arm B's from 18:18:26Z. C's stayed up all day and still works.
- gluetun then restarted its VPN internally every ~6 s (A 7,429 times): "Wireguard setup is complete", then its health check's DNS lookups time out.
- After the day, freshly created gluetun containers with the same `wg0.conf` still got no traffic. So the PIA servers stopped accepting those keys: server-side removal at different ages, not a fixed expiry.

## The constraints (CR-SPEC-round1, `docs/decisions/2026-11-27-CR-SPEC-round1.md`, and the run sheet)
- Class 1 (infrastructure) invalidates the day for every arm: "a tunnel without a handshake for more than 180 s, or handshake gaps on 2 or more tunnels". The round allows 2 repeated days, and a recurrence after a repair counts too.
- Round-1 stacks never restart by themselves, and Lodestar shares gluetun's network namespace, so recreating gluetun mid-day ends the arm's run.
- The leak-test guarantees hold throughout: an arm's traffic never leaves outside its tunnel.
- The owner places PIA login files; the repo, logs, archives and messages never carry a credential, token, address or key.

## The task
1. **Step 0, research and plan, then wait for the runner's go.** Find out what PIA actually does: the manual-connections method, the token's lifetime, whether re-registering the same public key on the same server restores the peer, and whether the server's answer (peer address, port, assigned address) can change. Use public sources and cite them. Find out whether gluetun's internal VPN restart re-reads `wg0.conf`, or whether the running interface can be updated in place (for example `wg set` inside the namespace) without recreating the container.
2. **Design** the smallest mechanism that restores a lost peer within 180 s with no container restart. For example, a per-arm host-side watchdog that reads the latest handshake age inside the arm's namespace and, past a threshold well under 180 s, re-registers the same key and updates the peer in place. Cover:
   - where the token and login live and how long they last;
   - how the re-registration reaches PIA without the arm's traffic leaving its tunnel;
   - what's recorded per event (time, arm, outcome; never an address or key), so the runner can classify it;
   - what happens when re-registration fails;
   - its own tests with stubs.
3. **Say plainly in step 0** whether a rule change is needed. For example: does a sub-180 s restoration on two tunnels on one day still count as "handshake gaps on 2 or more tunnels"? A rule change is the runner's call, recorded in your decisions file and flagged to the owner. Name it; don't decide it yourself.
4. Estimate the size. If it's over about 1,500 changed lines, propose a split.

## Rules
- Follow `.claude/skills/steward/SKILL.md`. Run `/security-review` before ready.
- No fixed sleeps in tests (condition waits, deadline of at least 10 s).
- You don't touch the owner's machines. The owner runs anything on lodestar-host from the run sheet.
- **Finish:** a fresh independent reviewer, then message the runner `ready <PR> <full sha>`. The runner merges.
