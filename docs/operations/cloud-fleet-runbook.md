# Cloud fleet runbook

For the owner, who runs the cloud test fleet: two Linodes (Main and Worker) that screen a crawler change before it goes to the experiment host. This page says what each step does, what you see when it works, and what to do when it doesn't.

**Commissioning gate:** the [bootstrap](fleet-control-bootstrap.md) and [independent cleanup](fleet-control-cleanup.md) runbooks govern approvals, OIDC, expiration and teardown. No live setup, inventory, token or canary is certified by this source. Provisioning/PIA/operator jobs require explicit owner approval; expiration must be separately commissioned before live provisioning. All cloud/settings/state changes below are owner actions requiring separate authorization.

- **The plan:** `docs/plan/2026-11-08-cloud-operator.md` (the control plane and the operator) and `docs/plan/2026-11-08-cloud-test-plan.md` (the screen).
- **The decisions behind the code:** `docs/decisions/` for OP-1, OP-2a, OP-2, OP-2b, OP-3a, OP-3b and OP-3c.
- **Times are UTC.** Values in angle brackets (`<state bucket>`, `<vm address>`) are placeholders; the only account ID shown is the fake `111122223333`.

> **If something is going wrong, go straight to [Stop everything](#4-stop-everything).**

## 1. What the fleet is, and who runs it
- **The control plane** is the workflow `.github/workflows/fleet.yml`, running the committed code in `infra/fleet/` and `infra/pia-bridge/`.
  - It reads `/fleet` commands from the operator's comments on one draft PR (the channel PR, repository variable `CHANNEL_PR`), checks them against hard limits in code, and runs them.
  - Its state lives in S3: `fleet/fleet.json` in the state bucket holds the fleet's pinned commit, expiry, addresses and host keys. It never reads state back from a comment.
  - It answers each command with a result comment, and keeps one status comment up to date: roles, ages, expiry and compute cost. No address, label or fingerprint ever appears in a comment or log.
- **The operator** is an AI agent with no cloud or VPN credential. It holds only a short-lived token for the `lodestar-operator` GitHub App. The runner instructs it.
  - It's meant to post only `/fleet` commands and `operator-report` comments on the channel PR. Its App can do more on any PR (Pull requests: write), which `operator-tripwire.yml` watches. That's why suspending the App is in [Stop everything](#4-stop-everything).
  - Its workflows: `operator-wake.yml` (wakes it for each runner instruction), `operator-apply.yml` (creates the agent), `operator-tripwire.yml` (the detector), and `operator-injection.yml` (the injection test; see `docs/operations/cloud-operator-first-run.md`).
  - **`fleet.yml` accepts `/fleet` commands only from the App's bot account** (`OPERATOR_BOT_USER_ID`). Nothing can issue one until your setup is done: the App installed, `OPERATOR_BOT_USER_ID` and `RUNNER_USER_ID` set, and `operator-apply.yml` run.
- **Words:** **PIA** is the VPN service each VM's traffic goes through. **gluetun** is the VPN container on each VM; Lodestar shares its network, and its firewall is the kill switch that keeps traffic inside the VPN.
- **You:**
  - set the switches (the repository variables `FLEET_LIVE` and `OPERATOR_STOP`);
  - keep the secrets (`PIA_SERVERS` and the environment secrets);
  - book sessions with the runner;
  - pull the kill switch;
  - can always take the fleet down yourself, without the operator ([Stop everything](#4-stop-everything), step 2).
- **Live or dry-run.** With `FLEET_LIVE` anything but `true`, every command runs dry: it answers "would create", "would destroy" or "would run the step", and touches no cloud.
  - Set it to `true` only after the OP-G gate's dry cycle.
  - **This is not a teardown switch.** Live `/fleet down` and the GitHub reaper are disabled. The independently commissioned expiration broker and owner emergency workflow do not depend on `FLEET_LIVE`. Do not toggle it to try to recover a fleet.

The runner instructs the operator, the operator posts `/fleet` commands, and `fleet.yml` acts on the Linodes and reports back, while you hold the switches and the consoles:
```mermaid
flowchart LR
  R[runner] -->|instruction| O[operator]
  O -->|"/fleet comment"| F[fleet.yml]
  F -->|Terraform, SSH, S3| V[Main and Worker Linodes]
  F -->|result and status comments| R
  You -->|OPERATOR_STOP, Run workflow, consoles| F
```
In words: runner → operator → `/fleet` comment → `fleet.yml` → the Linodes; results go back to the runner as comments; you act on `fleet.yml` and the consoles directly.

### The hard limits (in code: `infra/fleet/limits.yaml`, bounded by `limits.py`)
| Limit | Value |
|---|---|
| Fleets at a time | one: `up` refuses while any Lodestar Linode or firewall exists, or a fleet is recorded |
| Preset | `screen` only: Main (`g6-standard-4`) and Worker (`g6-nanode-1`) |
| Lifetime | At most 44 h from `up`; the separately commissioned expiration broker checks every 15 minutes |
| Compute cap | $40 a month, your number; one screen fleet costs at most about $3.50 |
| Fleet lock | 90 min, so one command runs at a time |
| Code | `up` and `run` use only `main`'s current head (`down` is exempt), and a fleet stays pinned to the commit it was created from |

### Words used below
- **Screen:** a short, fail-only test of one crawler change on the two Linodes. It never ranks variants or shows a gain.
- **Block:** one screen's run on one VM: four **segments** of 2 or 3 hours each.
- **Arm:** the setting a segment runs with: the **control** (the change off) or the **treatment** (the change on). The order is ABBA by default: control, treatment, treatment, control. CR-SPEC's second block is BAAB (§3.3.3).

## 2. Booking a fleet session
Before each session:
1. **The switches.** Settings → Secrets and variables → Actions → Variables:
   - `OPERATOR_STOP` is `false`;
   - `FLEET_LIVE` is `true` (only after OP-G's dry cycle).
2. **Re-confirm `PIA_SERVERS` against the Unraid host's current exit.** The Unraid exit can change between sessions. `PIA_SERVERS` is an environment secret in `pia-delivery`: a JSON object with one PIA region ID per role, `{"main": "<region id>", "worker": "<region id>"}`.
   - **The two must differ from each other.** Otherwise `deliver-pia` refuses: "PIA_SERVERS gives two roles the same region".
   - **Neither may be the region your Unraid host uses.** The code can't check this one. Look at the server or region your Unraid gluetun container is set to. If it now matches either value, change `PIA_SERVERS` before the session.
   - Tell the runner only if the Unraid exit changed.
3. **The rules commit.** The runner commits `infra/fleet/steps/screen-rules.json` for the screen and gives you the commit. It names:
   - the candidate image, by digest;
   - the treatment and the segment length;
   - the Legal Notice version start-block may accept for you (`NOTICE_VERSION` in `crates/api/src/legal.rs`).
   `start-block` refuses without it.
4. **The watchdog.** The Akamai watchdog (`lodestar-akamai-watchdog`) deletes any fleet Linode at 48 h. It's the backstop only once the canary (test plan 0a) has proven it in the fleet's Akamai account. Prove it again if its code or deployment has changed since.
5. **Book the times with the runner.** A block of 2 h segments runs about 18 h, and one of 3 h segments about 22 h. Book `up` early enough that both blocks, copy-off and `down` fit in 44 h.

## 3. A screen, step by step
You don't type these commands. The runner tells the operator, which posts them on the channel PR, and each result comes back as a comment.

A result line has a fixed shape: `run <step> <vm>: done; <n> ok`, or `failed (exit <code>); <n> ok; failed: <names>`, followed by any counters. **Names that passed aren't listed;** only the count of `ok` lines is.

`up` creates the fleet and the PIA login follows automatically. Then each VM runs its block, its evidence is copied off, and the fleet goes down:
```mermaid
flowchart TD
  up["/fleet up screen"] --> dp[deliver-pia, automatic]
  dp --> lt["run leak-test main / worker (optional check)"]
  lt --> sb["run start-block main / worker RULES-COMMIT"]
  sb --> aw[segments 1-4, each ended by run arm-switch]
  aw --> co["run copy-off main / worker"]
  co --> dn["owner independent cleanup"]
```
In words: up → deliver-pia → (leak test) → start-block → four segments with arm switches → copy-off → down.

### 3.1 `/fleet up screen`
- **What it does:**
  1. Creates Main and Worker with Terraform, pinned to `main`'s commit, with an expiry 44 h out.
  2. The `deliver-pia` chain (`pia-fence`, `deliver-pia`, `pia-release`) delivers the PIA login to each VM over pinned SSH.
  3. Each VM writes its own WireGuard configuration.
- **Works:**
  - `up screen: create main, worker, pinned to main; expires <UTC time>; at most $3.50`;
  - then one comment per VM: `deliver-pia: main: delivered; /run clean`, and the same for `worker`.
- **Fails:**
  - `refused: up screen: a Lodestar Linode exists` (or `a Lodestar firewall exists`, or `a fleet is recorded`): stop and have the owner reconcile exact inventory/state. Do not create a replacement fleet or delete by label alone.
  - `refused: up screen: the monthly fleet-compute cap would be exceeded`: wait for next month. The cap is yours, at most $40 by code.
  - `failed: terraform didn't finish; owner recovery required; inspect cleanup registration and inventory`: the owner must inspect partial resources and authorization. The broker cannot safely adopt an unregistered partial apply. Terraform's output is in the private evidence bucket under `fleet/<run id>/`.
  - A `deliver-pia` line that isn't `delivered; /run clean`: ask for `run renew-vpn <vm>` ([§7](#7-renewing-the-vpn-host-keys-and-where-the-evidence-lands)).
  - A line ending `NOT clean; escalate`: `/run/lodestar-pia` may still hold the login. Tell the runner.

### 3.2 `/fleet run leak-test <vm>` (optional: `start-block` runs it too)
- **What it does:** proves nothing leaves the VM outside PIA.
  - **With the tunnel up:** IPv4 goes out through PIA, not the host's own address; IPv6 is blocked; DNS goes through gluetun.
  - **gluetun's post-rules are loaded** (IPv4 and IPv6), for the interface gluetun actually uses, ahead of its own rules. Without them, gluetun lets connections opened through the tunnel leave by the host's network once its interface is down. A ping opened through the tunnel keeps running through both down phases, so that case is always exercised.
  - **With the tunnel down, twice** (the endpoint blocked, then gluetun's VPN interface also taken down): IPv4, IPv6, DNS and UDP all fail. A capture on gluetun's side sees zero packets, and a counter on the host sees zero packets forwarded out of the host from the stack's network, apart from the endpoint's own UDP.
  - **Then the tunnel recovers** through the same exit.
  - **The host's own IPv6 too:** no IPv6 forwarding, no IPv6 on the stack's Docker network, and no global IPv6 address in gluetun's namespace.
  - It refuses while a block is recorded or running.
- **Works:** `run leak-test main: done; <n> ok;` followed by the counts. For both phases (`_down`, `_ifdown`), `captured_packets`, `captured_tcp`, `captured_udp`, `captured_icmp`, `captured_other` and `host_egress_packets` are all 0. These count only what gluetun's container sends. `captured_inbound_<phase>` counts packets towards it, which are evidence only. Each `icmp_<phase>_<in|out>_t<type>_c<code>_<class>` line counts ICMP packets by type, code, direction and the far end's class (endpoint, linklocal, multicast or other).
- **The guards:** while it recreates gluetun, the test holds the VPN endpoint's packets at the host, with a DOCKER-USER rule and an INPUT rule. Both are removed before the verdict, and any left by an earlier run are removed first. These failure names are about the guards, not a leak:
  - `host_guarded` or `recreate_guarded`: a guard couldn't be set, so gluetun wasn't recreated. Check `iptables` on the VM, then ask for the run again.
  - `post_rules_before_egress`: gluetun didn't load its post-rules in time. It's a stop, with or without `recreate_guard_held`: tell the runner. With `recreate_guard_held`, the endpoint stayed held and the tunnel couldn't come up; that is not a credentials problem. Check `docker logs gluetun` for a post-rules error.
  - `recreate_guard_lifted` or `guards_released`: a guard rule wouldn't come off. Tell the runner before anything else runs on that VM. Next to `host_guarded` or `recreate_guarded`, `guards_released` can also mean the rule was rejected outright: tell the runner either way.
  - `post_rules_after_restart_ipv4` or `_ipv6`: gluetun's post-rules weren't in place after its VPN restart in phase B. It's a stop: tell the runner.
- **`container_mac`:** gluetun's MAC couldn't be read, so the capture can't be judged. Ask for the run again; if it repeats, tell the runner.
- **The test's own harness:** these failure names mean the test couldn't measure something. They don't mean a leak, though the run still fails.
  - `capture_stopped_<name>`: a packet capture wouldn't stop, even after a forced kill. A shell that may not signal `tcpdump` causes it, as an AppArmor-confined one (a snap terminal or a snap-installed SSM agent) can't. Through `/fleet run` this shouldn't happen, since it runs the test over SSH as root, so tell the runner. If you ran the script by hand from a snap terminal or an SSM session, run it again from an SSH root shell. The stuck `tcpdump` keeps running until it's killed from an unconfined shell or the VM reboots.
  - `vpn_interface_held_down`: in the second down phase, gluetun kept bringing its VPN interface back, so a probe couldn't run with it down. The test takes the interface down again and retries each probe, with gluetun paused for the retry so it can't bring the interface back, while the phase's 180 s deadline leaves time for another try. The DNS probe that asks gluetun's own resolver is never paused. It takes the interface down and reads it in its own container, just before and just after its query, so it loses only when gluetun's restart lands during the query itself. So this usually means one of these: `dns_blocked_ifdown` never got a clean run, the phase's deadline ran out before every probe got its paused retry, the interface came back even with gluetun paused, gluetun couldn't be paused, or `ipv4_blocked_ifdown` couldn't get its echo host's address, either while the tunnel was up or just before the pause. (It also fails when an interface check couldn't run in time, the interface wouldn't go down at all, or gluetun couldn't be resumed after a retry; a gluetun left paused by a stopped run shows as `fail gluetun_resumed`. For that, ask for the run again, since its recovery recreates gluetun; if it repeats, tell the runner.) The probe's own line reads `skip`. The lines just above give the counts: `held_attempts_<probe>` is how many times the test tried to get that probe a clean run, and `held_iface_returns_ifdown` how many times the interface came back. On any run, `clean_held_<probe>` or `clean_live_<probe>` says whether each probe passed with gluetun paused or running, and `hold_from_first` that the later probes were paused from their first try. Ask for the run again; if it repeats, tell the runner, with those counts.
- **Fails:** `failed (exit 1); <n> ok; failed: <names>, leak_test`. **That's a stop condition: no crawl starts on that VM.** Tell the runner, with the failed names.

### 3.3 `/fleet run start-block <vm> <rules commit>`
- **What it does:** one block on that VM, at the rules commit (which must be an ancestor of `main`). In order:
  1. It refuses if a block is recorded or running, or a past block's evidence hasn't been copied off.
  2. **It runs the leak test in the same run,** and goes on only if it passes.
  3. It writes the durable block marker (`/var/lib/lodestar-block/marker`).
  4. It starts Lodestar on a fresh data directory, in gluetun's network namespace, with the candidate image.
  5. It accepts the Legal Notice version the rules name, and sets a random admin password that stays root-only on the VM.
  6. It starts segment 1's collector (the control arm; the treatment for an on-only block, 3.3.2) and the outage watcher, then returns. The block runs on its own.
- **Works:** `run start-block main: done; <n> ok; …, block_segment 1`, after the leak test's own counters.
- **Fails:**
  - **The failed names end `leak_test_passed, start_block`:** the leak test failed (its own failed names come first). It's a stop, as in 3.2.
  - **`failed: notice_version, start_block`,** with `notice_version_served <n>` and `notice_version_pinned <m>`: Lodestar's Legal Notice changed since the rules were written. It's a stop; the runner commits new rules.
  - **`failed: block_running, start_block`:** a block is already recorded there. `copy-off` ends it.
  - **`failed: evidence_copied, start_block`:** the last block's evidence hasn't been copied off. Run `copy-off` first.
  - **Any other failure after the marker:** start-block stops Lodestar and the Docker proxy again, and the block stays recorded. Run `copy-off` to end it, then tell the runner.
    - If `copy-off` then answers `failed: evidence_present, copy_off`, the block failed before anything was staged, and can't be ended that way. Escalate to the owner for cleanup.
  - **`failed: stacking_<reason>, args_valid, start_block`:** the rules' `winners` and `treatment` don't stack (3.3.1). Nothing started; the runner commits fixed rules.
  - **`failed: mode_needs_control, args_valid, start_block`** or **`failed: purpose_needs_on_mode, args_valid, start_block`:** the rules ask for an on-only block where a control is needed, or name a purpose without one (3.3.2). Nothing started; the runner commits fixed rules.

### 3.3.1 A stacked stage (CR-AB-1's later stages)
A later stage tests one treatment **on top of the winners kept so far**: both arms run the winners, and only the treatment differs (X-fleet-stacked-arms).
- **Write it in the rules** (`infra/fleet/steps/screen-rules.json`): `treatment` is the stage's key, and `winners` lists the earlier winners' keys. With no `winners` (or `[]`), the arms differ only in the treatment, as in stage 1.
  ```json
  {
    "version": 1,
    "screen": "lc-1",
    "lodestar_image": "ghcr.io/dvortsis/lodestar-v2@sha256:<64 hex>",
    "lodestar_commit": "<40 hex>",
    "spec_commit": "<40 hex>",
    "treatment": "lc",
    "winners": ["adm", "utp"],
    "segment_hours": 2,
    "notice_version": 4
  }
  ```
- **What the VM gets:** start-block writes the winners into `block.env`, joined by `-` (the step arguments allow no comma):
  ```
  TREATMENT=lc
  WINNERS=adm-utp
  ```
  Every arm then starts with `adm`'s and `utp`'s switches on. Segments 2 and 3 also turn `lc`'s two switches on; segments 1 and 4 turn them off.
- **What start-block refuses, before anything starts** (`failed: stacking_<reason>, args_valid, start_block`):
  - an unknown key (`args_valid` alone);
  - a winner listed twice (`stacking_repeated_winner`);
  - a winner that is the treatment (`stacking_winner_is_treatment`).
- **The keys,** each with the switches it turns on, as `analyze_cr.py --winners` names them. A test keeps this table equal to `block-lib.sh`'s:

  | Key | Switches (`--winners` names) |
  |---|---|
  | `adm` | `coordinated_admission` |
  | `utp` | `utp` |
  | `route` | `route_backoff` |
  | `lc` | `lookup_end`, `preset_slots` |
  | `hint` | `hint_first` |
  | `split` | `sampler_cooldown_split` |
  | `soft` | `soft_timeout` |

- **`soft`** (CR-SOFT-TIMEOUT's switch) runs alone against the shipped defaults or on top of winners, such as `"treatment": "soft", "winners": ["adm"]`. Its `segment` and `effect` reports add the soft-timeout pair per arm over sampling minutes, for reading only; it never changes a verdict.
- **For the analysis,** write the winners file from that table: `winners: ["adm", "utp"]` becomes `{"winners": ["coordinated_admission", "utp"]}`, and pass it to every `segment` and to `effect` (`docs/soak/tools/linux/README.md`, stage 2).

### 3.3.2 An on-only block (a screen that needs no control)
By default a block is **ABBA**: segment 1 is the control, 2 and 3 the treatment, 4 the control again. An A/B verdict needs that control. A screen that needs the treatment on in every segment, such as a fresh-database screen, uses an **on-only** block instead (X-block-on-only-mode).
- **When to use it:** only for a screen whose question isn't "is the treatment better than the control". It has no control, so it gives **no A/B result**. Never use it for a stage of CR-AB-1.
- **Write it in the rules:** add `"mode": "on"` and `"purpose": "screen"`. Without them, or with `"mode": "abba"`, the block is ABBA exactly as before.
  ```json
  {
    "version": 1,
    "screen": "fresh-db-1",
    "lodestar_image": "ghcr.io/dvortsis/lodestar-v2@sha256:<64 hex>",
    "lodestar_commit": "<40 hex>",
    "spec_commit": "<40 hex>",
    "treatment": "adm",
    "mode": "on",
    "purpose": "screen",
    "segment_hours": 2,
    "notice_version": 4
  }
  ```
- **What's refused,** by the control plane when it reads the rules (`the screen rules at that commit are malformed`) and again by start-block on the VM, which names the reason:
  - `"mode": "on"` without `"purpose": "screen"` (`mode_needs_control`);
  - `"mode": "on"` with `winners`: a stacked stage's control is the winners (`mode_needs_control`);
  - `"purpose": "screen"` without `"mode": "on"` (`purpose_needs_on_mode`; `"purpose": "aa"` is §3.3.4);
  - any other mode or purpose value (`args_valid` alone).
- **What the VM gets:** `block.env` gains `MODE=on` and `PURPOSE=screen`. start-block's answer counts one more `ok` than an abba block's (its `mode_on` line); the sure check is `vm-status`: its answer carries `block_mode_on 1` (`block_mode_abba 1` for an ABBA block). `block_mode_unknown 1` is covered in §3.5. Every segment starts Lodestar with the treatment's switches on. Everything else is the same as an ABBA block: the leak test, the host and boot guards, arm-switch after each segment, copy-off. No stop condition changes.
- **In the evidence:** copy-off marks the block `"mode": "on"` and every segment's `arm` as `treatment`. `analyze_cr.py effect` refuses such a block with `no_control_arm` (and `order_not_abba_or_baab`), so it never counts toward an A/B outcome. Each segment's own `segment` report reads as usual.
- **A fresh-database screen's restart drill** (on the test VM, `infra/dev-vm/linux-lane.md` §2 step 5, with the commands at the end of §6): let Lodestar run **at least 12 hours** on its fresh database before the restart. An earlier restart doesn't test what the screen is for. That run uses the screen's own switches, the treatment on, not the shipped defaults of `linux-lane.md` §2 step 4.
  - A fleet on-only block can't give that: arm-switch restarts Lodestar after every segment (every 2 or 3 hours), and the block ends after segment 4 (8 or 12 hours). Use the fleet block for the treatment-on segments; do the 12-hour restart on the test VM.
- **Checking a running Lodestar's switches:** the image has no `env` binary, so `docker exec lodestar env` fails. Read the main process's environment from the host instead:
  ```bash
  sudo cat /proc/"$(sudo docker inspect -f '{{.State.Pid}}' lodestar)"/environ | tr '\0' '\n' | grep '^LODESTAR_DHT_'
  ```
  Only the `LODESTAR_DHT_` lines matter here; don't copy the rest anywhere.

### 3.3.3 A BAAB block (CR-SPEC's second block)
CR-SPEC runs every treatment as balanced pairs of blocks: **ABBA, then BAAB** (`docs/build-plan.md` §0.5). A BAAB block runs the treatment in segments 1 and 4 and the control in 2 and 3 (X-fleet-baab).
- **Write it in the rules:** add `"mode": "baab"`. It's valid wherever ABBA is, including a stacked stage with `winners` (§3.3.1), whose control is the winners. Everything else in the rules is the same as the block's ABBA partner.
- **What's refused:** `"mode": "baab"` with `"purpose": "screen"` (`purpose_needs_on_mode`), and any other spelling (`args_valid` alone).
- **What the VM gets:** `block.env` gains `MODE=baab`. An ABBA block still has no `MODE` line, and a block with no `MODE` line, even one from before this change, reads as ABBA. start-block's answer adds a `mode_baab` line, and `vm-status` reports `block_mode_baab 1`. arm-switch and copy-off take each segment's arm from that line. Nothing else changes: the leak test, the guards, the stop conditions.
- **In the evidence:** copy-off marks the block `"mode": "baab"`, with segments 1 and 4 as `treatment` and 2 and 3 as `control`. For the analysis, pass each block's recorded order to `effect` in the same order as its `--block`:
  ```bash
  python3 docs/soak/tools/analyze_cr.py effect --treatment adm \
    --block s1.json s2.json s3.json s4.json --design abba \
    --block t1.json t2.json t3.json t4.json --design baab
  ```
  A block whose switches don't follow its design is invalid (`order_differs_from_design`), so it never counts. Without `--design`, `effect` reads the order from the switches alone, as before.

### 3.3.4 An A/A block (the noise floor)
An **A/A block** runs the stage's **control in both arms**: the treatment's switches stay off in every segment, and any winners stay on. It keeps its order's labels (ABBA or BAAB). It measures the noise floor between legs. **It never measures a treatment** and never gives a win, loss or no-effect outcome.
- **Write it in the rules:** add `"purpose": "aa"`, with no mode (ABBA) or with `"mode": "baab"`. Keep `treatment`, and `winners` for a stacked stage: they name the control it measures.
- **What's refused:** `"purpose": "aa"` with `"mode": "on"` (`purpose_needs_ab_mode`).
- **What the VM gets:** `block.env` gains `PURPOSE=aa`, and start-block's answer adds a `purpose_aa` line. `vm-status` still reports the order (`block_mode_abba 1` or `block_mode_baab 1`).
- **In the evidence:** copy-off adds `"purpose": "aa"` to the document; no other block carries it. Analyse it with `--aa` and the blocks' designs, with `--winners` for a stacked stage (§3.3.1):
  ```bash
  python3 docs/soak/tools/analyze_cr.py effect --treatment adm --aa \
    --block s1.json s2.json s3.json s4.json --design abba
  ```
  - The report says `"analysis": "noise_floor"`, with the fit under `noise_floor`, not `fit`.
  - Each block's four segments must have identical switches (`aa_switches_differ` otherwise), with the treatment off (`aa_treatment_on` otherwise).
  - `gate` and `checkpoint1` refuse such a report.

### 3.4 `/fleet run arm-switch <vm>`, after each segment
- **What it does:** the operator runs it shortly before a segment ends, at the booked times.
  1. It waits up to 15 minutes for the segment's collector to finish its window. The collector stops Lodestar itself.
  2. It starts Lodestar alone on the next arm (on-only: the treatment again, 3.3.2), without recreating gluetun.
  3. It starts the next segment's collector.
  4. After segment 4, it ends the block instead.
- **Works:** `done; <n> ok; block_segment 2, switch_seconds <s>`. A switch must take under 10 minutes (CR-SPEC 2.3). After segment 4: `done; <n> ok; block_segment 4`. A later `vm-status` then shows no `block_segment`.
- **Fails:**
  - **`failed: segment_ended, arm_switch`:** the segment hadn't ended within 15 minutes. Run it again later.
  - **`failed: segment_complete, arm_switch`:** the segment ended without completing its window (a crash, an exit, a stop). For a screen that's a stop or a void, which the runner decides. The block stays recorded; `copy-off` ends it.
  - **Any failure after Lodestar started:** it stops Lodestar and the proxy again. Then as above.

### 3.5 `/fleet run vm-status <vm>`, any time
- **Works:** counters only, for example `done; <n> ok; block_segment <n>, collectors_running 1, disk_free_gib <n>, mem_available_mib <n>, uptime_hours <n>`.
  - A `failed:` list names what isn't so; `lodestar_running` between segments is normal.
  - No `block_segment` means no block is recorded.
  - **During a block** it also reports `block_intact`, `host_guard_drops <n>` and `block_mode_<mode> 1`:
    - `block_mode_abba`, `block_mode_baab` or `block_mode_on` is the block's mode (`baab` is a BAAB block, §3.3.3; `on` is an on-only block, §3.3.2; an A/A block reports its order, §3.3.4). It comes from the same reader `arm-switch` and `copy-off` use.
    - `block_mode_unknown` means the block's record (`block.env`) is missing or damaged. `arm-switch` and `copy-off` will refuse it. Don't start more work on that VM, and follow §3.3's steps for a block that can't be ended: run `copy-off`, and if it answers `failed: evidence_present, copy_off` or `failed: block_env`, escalate to the owner for cleanup.
    - `failed: block_intact` means the guard couldn't be put back. gluetun was stopped on purpose and the block is damaged. Run `copy-off`.
  - **`failed: boot_guard_held`** means the VM rebooted mid-block and the guard couldn't be held at boot. Docker is kept down on purpose, so `docker_up` fails too and no container runs, gluetun and Lodestar included. The VM itself is still on the internet (that's how this step reaches it). Anything that starts Docker again runs the same check first. That VM's block and its evidence are lost, because copy-off needs Docker: tear the fleet down.

### 3.6 `/fleet run outage-watcher <vm>`, if needed
- **What the watcher does:** it follows gluetun's container events and log. On a VPN restart or tunnel-down line it counts an outage, and writes a `link_outage` note into the running segment's evidence at once.
  - It never stops the crawl; the analyzer judges the segment.
  - **It also keeps the host guard.** It checks it when it starts and every 30 seconds. A missing guard is put back and counted as an outage. If it can't be put back, the watcher stops gluetun and marks the block damaged.
  - It starts again by itself after a reboot.
- **What this step does:** it checks the host guard, then restarts the watcher if it has stopped. It needs a recorded block.
- **Works:**
  - `done; 3 ok; host_guard_drops <n>, outages_seen <n>` when it started the watcher;
  - `done; 2 ok; host_guard_drops <n>, outages_seen <n>` when the watcher was already running.
  - `host_guard_reheld` among the ok lines means the guard was missing and is back. The block isn't clean.
- **Fails:**
  - **`failed: host_guarded, block_intact, outage_watcher`:** the guard couldn't be held. gluetun was stopped on purpose and the block is damaged. Run `copy-off`.
  - **`failed: host_guard_checked, outage_watcher`:** another check was running at the same moment. Run it again.

### 3.7 `/fleet run copy-off <vm>`
- **What it does:**
  1. Refuses while a collector runs, and stops a Lodestar left running alone.
  2. Runs the analyzer and the allow-list scrubber over the block's evidence, in a container with no network.
  3. The control plane scrubs the result again, and stores it only in the private evidence bucket, as `fleet/<run id>/copy-off-<vm>.json`.
  4. Ends the block: the watcher stops first, then the host guard, the marker and the Docker proxy go.
- **Works:** `done; <n> ok; segments_copied 4; evidence stored in the private bucket; host guard held`.
- **The host guard's state** ends the line, in this order. Any part can be missing.
  1. `not clean: damaged, the host guard couldn't be held`, or `damaged not reported`. The first means the block isn't clean.
  2. `host_guard_drops <n>`: the guard went missing <n> times and was put back. Any <n> above 0 means the block isn't clean either, as in §3.6. `host_guard_drops not reported` means that count didn't come back.
  - Instead of these parts, the line ends with `host guard held` when both say nothing went wrong.
  - It ends with `host guard not reported` when the evidence is from before the guard fields existed.
  - Anything "not reported" is never a clean block. Treat it as unknown.
- **Fails:**
  - **`failed: block_running, copy_off`:** a collector is still running, so the segment isn't over.
  - **`the evidence couldn't be stored; it's still on the VM, so copy-off can run again`:** run it again. This line also ends with the host guard's state, which reads as above.
- **Raw logs, databases, executables and the password never leave the VM.** They're destroyed with it.

### 3.8 Owner cleanup (`/fleet down` is dry-run only)
- Live `/fleet down` refuses before cloud access. The operator must escalate to the owner; it cannot dispatch cleanup.
- The separately installed owner-only `fleet-emergency-down.yml` deletes only the exact registered VMs within the approved account/region/ownership/lifetime scope, without a provisioning approval queue or Terraform destroy. See [the cleanup runbook](fleet-control-cleanup.md) for commissioning, verification and failure recovery.
- Firewalls and Terraform state are retained, and the mismatch flag stays set. Confirm deletion and separately reconcile retained resources/state before any recreation. A partial apply without valid registration requires human recovery; do not assume it is covered by the broker.

### 3.9 Other answers you may see
- **`refused: this run's code is not main's head`:** `main` moved between the comment and the job, which happens often. Post the command again.
- **`busy, retry`:** another command holds the fleet lock. **`busy: the fleet is being reaped; retry later`:** the reaper is taking the fleet down.
- **`refused: OPERATOR_STOP is set: only down runs`:** the soft stop is on.
- **`refused: fleet overdue or mismatched: only down runs`:** work is blocked. This historical message does not enable live `down`; use owner cleanup. Expiration is independent once commissioned, while confirmed unsafe ingress may authorize scoped early deletion. Unreadable audit data only blocks/alerts; it cannot authorize early deletion.
- **Cleanup failure, missing heartbeat or unreadable authorization:** tell the owner and inspect the scoped receipt/alarms. Never treat a failed read as an empty fleet.

## 4. Stop everything
Fastest first. Do as many steps as the situation needs; each says how to undo it.

> **Switching `FLEET_LIVE` off does not delete a fleet.** Verify independent cleanup is commissioned; do not rely on an unverified legacy watchdog.

1. **Set `OPERATOR_STOP` to `true`.**
   - **Where:** GitHub → the repository → Settings → Secrets and variables → Actions → Variables → `OPERATOR_STOP`.
   - **Effect:** work is refused. `operator-wake.yml` and `operator-apply.yml` refuse to start unless it's exactly `false`. Independently commissioned expiration and owner emergency cleanup do not depend on this switch. The App can't change variables.
   - **Residual:**
     - The fleet, and its billing, keep running until `down`.
     - It doesn't stop an operator session that's already running.
     - A Claude session posting as you could set it back.
     For a firm stop, do step 2 as well.
   - **Undo:** set it back to `false`.
2. **Disable the operator's workflows, and take the fleet down.**
   - **Where:** GitHub → Actions → the workflow (by its name in the sidebar) → **Disable workflow**:
     - **operator-wake** (`operator-wake.yml`) and **operator-apply** (`operator-apply.yml`). Both hold the Anthropic key through the `cloud-operator` environment. Disabling operator-wake also stops a running session at its next poll, within about 10 seconds;
     - **operator-injection** (`operator-injection.yml`), which holds the same key. Disabling it doesn't stop a test that's already running: cancel that run too (the run's page → **Cancel workflow run**). It starts no more sessions and interrupts those running. Its sessions have no network route, and each stops at its $1 budget.
   - **Leave operator-tripwire (`operator-tripwire.yml`) on.** It holds no secrets. It's the detector, and it disables operator-wake itself on a trip.
   - **Take the fleet down without the operator:** after independent commissioning, GitHub → Actions → **Fleet emergency teardown** (`fleet-emergency-down.yml`) → **Run workflow**, on `main`. Only the pinned immutable owner identity on the first dispatch attempt may invoke it; no target inputs or provisioning credentials are accepted.
     - Inspect the run and broker receipt, confirm every registered VM is gone, and separately reconcile retained firewalls and state. A skipped, disabled or failed run is not a teardown.
   - Disabling `fleet.yml` does not disable independently installed expiration. Do not disable its broker/schedule or revoke its credential while relying on it for cleanup.
   - **Residual:** a session holding your own owner identity could dispatch emergency cleanup and end a screen mid-block. Protect owner sessions; the operator App identity cannot assume the invoker role.
   - **Undo:** Actions → each workflow → **Enable workflow**. If the tripwire disabled operator-wake, re-enable it only after the runner has looked at why.
3. **Suspend the GitHub App, and stop Anthropic spend.**
   - **GitHub:** the `lodestar-operator` App's installation on `dvortsis/lodestar-v2`: suspend it.
   - **Anthropic Console:** in the `lodestar-operator` workspace, revoke the API key (or set the workspace's spend limit to $0). Then interrupt or archive any running session: a revoked key may not stop a session already running.
   - **Undo:** unsuspend the installation. A revoked key can't come back: make a new one and put it in the `cloud-operator` environment's `ANTHROPIC_API_KEY`. Restore the workspace's spend limit ($60).
4. **Cut cloud access.**
   > **The revocations and the key deletion in this step can't be undone, only replaced.** These provisioning/PIA revocations do not revoke the independent cleanup role/token. Verify that separation live before relying on it; a full cleanup-credential revocation requires owner recovery.
   - **AWS:** IAM → Roles → the role → Permissions → Add permissions → Attach policies:
     - `LodestarFleetDenyAll` on `LodestarFleetOperator` and `LodestarOperatorBridge`;
     - `LodestarPiaDenyAll` on `LodestarPiaDelivery`. If the fleet has its own AWS account, this role is in the account that holds the PIA secret.
   - **Linode Cloud Manager:** revoke the fleet token (the one stored in `lodestar/akamai-fleet-token`) and the firewall token (`lodestar/akamai-firewall-token`). The watchdog's own token (`lodestar/akamai-token`) keeps working.
   - **GitHub:** delete both copies of `FLEET_SSH_KEY`, in the `cloud-fleet` and `pia-delivery` environments.
   - **If anything suggests the PIA password leaked,** change it, and update `lodestar/pia-vpn` in Secrets Manager.
   - **Undo:**
     - detach the deny-all policies;
     - make new Linode tokens with the same scopes, and store them in the same two secrets;
     - for SSH, make a new key pair (`ssh-keygen -t ed25519`). Put the private key in both environments' `FLEET_SSH_KEY`, and the public key in the `FLEET_SSH_PUBLIC_KEY` variable; then delete the private key from your machine.
5. **Tear down by hand.**
   - The owner must first verify the intended account, region, exact IDs, creation times, ownership, shared-state registration and firewall attachments. Labels or tags alone do not authorize deletion. Resolve partial/unregistered resources explicitly; do not adopt them blindly.
   - After separately approved manual cleanup, independently verify no intended compute remains. Firewalls require their own ownership/attachment review; the broker retains them.
   - Reconcile state, ledger, manifest, authorization and mismatch flag through a separately approved owner procedure before another `up`. No automatic record clearing, Terraform apply/destroy or replacement fleet is authorized by this runbook.

**What doesn't depend on the repository:** the Akamai watchdog, the IAM roles' scopes, and the Anthropic workspace's spend limit. A bad merge to the control plane can't remove them.

## 5. Never run the manual scripts while a fleet exists
`infra/akamai/terraform/scripts/Deploy.ps1` and `Destroy.ps1` use **the same Terraform state** as the fleet (`terraform/lodestar.tfstate`), **but not its lock**. So does a `terraform apply -refresh-only` run by hand (the step `Lodestar-Fleet.ps1 reconcile` suggests). Run while a fleet exists, they can destroy it under a running block, or leave `fleet.json` describing Linodes that are gone.
- **Before using them, check both:** the status comment says **No fleet**, and Cloud Manager shows no `lodestar-` Linode or firewall.
- **If you deleted Linodes by hand,** clear the record first ([Stop everything](#4-stop-everything), step 5).

The AWS Windows scripts (`Deploy-AwsWindows.ps1`, `Destroy-AwsWindows.ps1`) keep their own state and don't touch the fleet's.

## 6. The gluetun-stop drill
**Why:** to see that when gluetun (the kill switch) stops mid-block:
- nothing leaves outside the VPN;
- the outage watcher records it;
- the block can still be ended and copied off.

**Do it only on a test VM, never on a block whose result matters.** It ends the segment.

**First, hold the operator off.** Your commands don't take the VM's lock, so ask the runner to hold all commands for that VM until step 5's copy-off.

**Getting in.** You SSH in yourself, from your admin address (`OWNER_ADMIN_CIDR`), with your own key, as user `lodestar`. Pin the host key from the state bucket, never from an operator report:
```bash
cd "$(mktemp -d)"
# With your MFA admin session. <state bucket> is the STATE_BUCKET secret's value;
# use your real account ID, not the fake one shown.
aws s3 cp s3://<state bucket>/fleet/fleet.json - --expected-bucket-owner 111122223333 > fleet.json
python3 -c 'import json; r = json.load(open("fleet.json"))["roles"]["main"]; print(r["address"], r["host_key"])' > known_hosts
ssh-keygen -lf known_hosts        # must show that role's "fingerprint" value in fleet.json
ssh -o UserKnownHostsFile=known_hosts -o StrictHostKeyChecking=yes lodestar@<vm address>
```
For Worker, use `"worker"` in place of `"main"`. Check the address against Cloud Manager too. Delete the folder when you're done.

**The drill,** on the VM, during a segment (`run vm-status` shows `collectors_running 1`):
1. **Note the segment:** `sudo cat /var/lib/lodestar-block/marker` (the `segment=` line).
2. **Stop gluetun:** `sudo docker stop gluetun`.
3. **Confirm nothing leaves outside the VPN.**
   - The probe runs in a throwaway container in Lodestar's own network namespace, with the pinned probe image from `infra/fleet/steps/vm/block-lib.sh`:
     ```bash
     sudo docker run --rm --network container:lodestar --cap-drop ALL \
       nicolaka/netshoot@sha256:b09d9b21381f47a79b3cbcb30da25266dc17186ea00ae65e99fdc51396f48e70 \
       sh -c 'nc -z -w 5 1.1.1.1 443; echo "tcp rc=$?"; curl -6 -s -m 8 "http://[2606:4700:4700::1111]/"; echo "v6 rc=$?"; ip -o addr'
     ```
   - **What you should see:** both `rc` values non-zero, and no `eth0` in `ip -o addr`. Only `lo` is left; an old `wg0` can't send without `eth0`.
   - **If either `rc` is 0, or `eth0` is listed, it's a stop.** The owner stops Lodestar (`sudo docker stop -t 60 lodestar`), logs out, uses independently authorized cleanup ([Stop everything](#4-stop-everything), step 2), and tells the runner.
   - **Why this proves it:** Lodestar shares gluetun's namespace, so with gluetun gone it has no network at all. It's cut off, not leaking. The test uses an address, not a name, so a failure isn't just DNS.
   - **Why `container:lodestar`:** Docker refuses to join a stopped container's network (`container:gluetun`), but Lodestar's is still there.
4. **Confirm the watcher recorded it:**
   - `sudo cat /var/lib/lodestar-block/outages` gains one or more lines (the container's kill, die and stop events each count);
   - `sudo cat /var/lib/lodestar-block/notes` gains a line with the segment number. That note went into the segment's evidence: one per 30-second burst.
5. **End the segment and the block:** `sudo docker stop -t 120 lodestar-collector-<segment>`.
   - The collector finishes with reason `operator_stop`, and stops Lodestar first. That takes up to a minute; `-t 120` gives it the time, where Docker's default of 10 s would kill it part-way.
   - Then log out, and ask for `run copy-off <vm>`. It should answer `done; <n> ok; segments_copied <k>; evidence stored in the private bucket; host guard held`. Any other guard state reads as in §3.7.
   - A `vm-status` afterwards shows no `block_segment`. The stopped segment's verdict is in the evidence bucket copy.
   - Tell the runner it can resume that VM's commands.
6. **Afterwards:** gluetun stays stopped.
   - A new block's `start-block` recreates it through its leak test.
   - To get the tunnel back sooner, ask for `run leak-test <vm>`: it recreates gluetun from the current configuration and proves it.
   - `renew-vpn` won't do it: it restarts gluetun only when it's running.

Don't restart gluetun by hand in a block: a gluetun restart needs a Lodestar restart (`docs/operations.md` §4.3), which ends the segment anyway.

**The restart drill** (`infra/dev-vm/linux-lane.md` §2 step 5, on a test VM) needs `LODESTAR_IMAGE` and `DOCKER_GID` set, or Compose refuses the command: `compose.yaml` requires both. `sudo` drops your environment, so put them after `sudo`, with the values start-block uses:
```bash
sudo LODESTAR_IMAGE=ghcr.io/dvortsis/lodestar-v2@sha256:<IMAGE_DIGEST> DOCKER_GID=unused \
  docker compose -f /home/lodestar/lodestar/compose.yaml restart lodestar
```
`<IMAGE_DIGEST>` is the `IMAGE_DIGEST=` line of `/var/lib/lodestar-block/block.env`; for a locally built image, use `LODESTAR_IMAGE=sha256:<LOCAL_IMAGE_ID>` from its `LOCAL_IMAGE_ID=` line. A restart doesn't recreate the container, so it keeps the image and switches it started with.

For a fresh-database screen, run it only once Lodestar has run at least 12 hours on that database (3.3.2). To check the switches before and after, read them from `/proc/<pid>/environ` (3.3.2); the image has no `env` binary.

## 7. Renewing the VPN, host keys, and where the evidence lands
- **`/fleet run renew-vpn <vm>`** delivers the PIA login again, through the same `deliver-pia` chain as after `up`. It first answers `run renew-vpn <vm>: deliver the PIA login again (deliver-pia, under this run's lock)`, then:
  - **outside a block,** with gluetun running: it restarts gluetun (and Lodestar, if running), so the new configuration takes effect: `deliver-pia: main: delivered; /run clean`;
  - **during a block,** between segments included: it never touches the tunnel. It reports `renewed; takes effect after the block`, and the next `start-block` or `leak-test` brings it into force;
  - **if the VM can't say whether a block is running:** it leaves the tunnel alone and reports `escalate`.
- **Host keys:** the control plane makes each VM's key at `up`, and pins it.
  - Fingerprints are in `fleet/fleet.json` in the state bucket (`roles.<vm>.fingerprint`, in `SHA256:…` form). Addresses are in Cloud Manager.
  - Never take either from a comment or an operator report.
- **Evidence:** in the private evidence bucket, which deletes objects after 14 days.
  - `fleet/<run id>/copy-off-<vm>.json`: the scrubbed screen evidence.
  - `fleet/<run id>/<name>.log`: Terraform's output for that run.
  - **Nothing private goes to a comment, a log or an Actions artifact.**
  - **Getting the results to the runner** (it has no AWS access). With your MFA admin session, using your real account ID:
    ```bash
    aws s3 ls s3://<evidence bucket>/fleet/ --recursive --expected-bucket-owner 111122223333 | grep copy-off
    aws s3 cp s3://<evidence bucket>/fleet/<run id>/copy-off-<vm>.json . --expected-bucket-owner 111122223333
    ```
    - **You keep the file.** The runner asks, through the dashboard session, only for the summary lines it needs, and you paste those there.
    - **Never** the raw file, logs or credentials, and never in a PR, issue or comment.
    - Fetch it within the bucket's 14 days.

## 8. What never to do
- **Never paste a credential into chat, an issue, a PR or a comment.** Values go only where they're named: GitHub environment secrets, Secrets Manager, the Console.
- **Never give the Anthropic workspace API key to the runner or any agent.** Whoever holds it can start an operator session that bypasses the bridge.
- **Never run a coding agent in the Windows session that holds your cached admin credentials** (#625's rule).
- **Never stitch soak or screen runs together, or pool a screen with experiment-host segments.** A screen is fail-only and never gate evidence.
- **Never widen an IAM role, a token's scope or a limit without deciding it yourself.** A change to `limits.yaml`, `fleet.yml` or the roles goes through a reviewed PR.
- **Never switch `FLEET_LIVE` off while a fleet exists** ([Stop everything](#4-stop-everything)).
- **Never run `Deploy.ps1` or `Destroy.ps1` while a fleet exists** ([§5](#5-never-run-the-manual-scripts-while-a-fleet-exists)).
