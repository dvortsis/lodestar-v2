# The 10M benchmark runner: setup

This page is for the owner. It sets up the machine that runs the 10M benchmark (`.github/workflows/bench-10m.yml`), the workflow that checks every §3 size and speed figure on a synthetic store of 10 million torrents. Steps 1–4 are yours: they need the machine or the repository's settings. Step 5 is a test run with the runner.

**What this needs from you:** about two hours, a spare machine (or a virtual machine) you can wipe, and admin access to the repository's settings.

## Why a separate machine, and the risk

GitHub's own runners are too small for 10M (the dataset is about 25 GB, and building it took 2 h 45 min on testerbox), and cloud containers varied by about ±50 % between runs. So the benchmark runs on a machine you own, registered as a **self-hosted runner**: a program on your machine that takes jobs from GitHub and runs them.

The risk: **this repository is public, and on a personal (non-organisation) repository GitHub can't restrict a runner to one workflow.** Any workflow file that names the runner's label can send a job to your machine, and that job runs whatever code its branch contains. Four safeguards cover this (your choice, `docs/owner-decisions.md` §2.47):

| Safeguard | What it stops | Step |
|---|---|---|
| (a) An isolated machine that's reset after every job | A hostile job finds nothing to steal (unless you use automatic restarts, which keep a key on the machine), can't reach your network and leaves nothing behind | 1, 2 |
| (b) A ruleset on release lines (`release/v1.0`, `release/v0.5.1`) | Collaborators and other accounts can't create or push the branches the benchmark runs on | 3 |
| (c) The `runner-guard` check | Flags any other workflow that names the label or could reach a self-hosted runner | already in the repo |
| (d) Approval for outside contributors' pull requests | A stranger's fork can't run any workflow until you approve it | 4 |

`runner-guard` **detects** misuse; it doesn't prevent it, because a pushed branch runs its workflows at the same moment the check does. The machine itself is the real barrier, so step 1 matters most.

**Terms used here:**
- **Label:** the name a workflow uses to pick a runner (`runs-on:`). This runner has one label: `lodestar-bench-10m`.
- **Ephemeral runner:** a runner that takes exactly one job and then removes itself from GitHub.
- **Dataset disk:** a disk that keeps the built 10M dataset between runs, so each run doesn't spend hours rebuilding it.

## Before you start

You need:
- **A machine to dedicate:** at least 4 CPU cores, 16 GB of memory, and an **NVMe** SSD with at least **100 GB free** for the dataset disk (the dataset, its working copy and an index rebuild). The §3 budgets are set for 4 cores and NVMe.
  - **A SATA SSD is accepted** where NVMe isn't available (runner, 2026-12-16, `docs/decisions/2026-12-16-runner-records-r61.md`). The budgets stay the same. A pass on SATA counts, since it passes on NVMe too. A fail on a row bound by disk speed (import write rate, index build, cold-cache search) goes to the runner, who decides it before it counts against a gate. Results from a SATA machine are kept as a series of their own, never mixed with other machines' figures.
  - **Never a hard disk (HDD) or a USB disk:** their numbers mean nothing against the budgets.
- **Ubuntu Server 24.04 LTS** on it, freshly installed.
- **Admin on `dvortsis/lodestar-v2`** for steps 2–4.

**Not this machine:** the Windows soak PC, the experiment host while a crawler run is on, your Unraid server, or any computer you use day to day.

**If the machine also holds logins or private data,** such as a remote-control login or data you import, safeguard (a) is weaker: a job that escaped its container could reach them. Decide that knowingly. The owner accepted it for testerbox (`docs/owner-decisions.md` §2.117).

## Step 1 (you): Set up the isolated machine

**Recommended:** a virtual machine on a host you don't otherwise use, or a spare mini PC.

1. Install Ubuntu Server 24.04 LTS. Create one ordinary user, `bench`. Don't copy any SSH keys, password managers, cloud logins or GitHub tokens onto it.
2. Put it on a network of its own: a guest VLAN or guest Wi-Fi, or a firewall rule that lets it reach the internet but **nothing on your home network** (your router, NAS, Unraid server and other PCs).
   - **A machine on the ISP's router,** apart from the router your other machines sit behind, already meets this point (testerbox, `docs/owner-decisions.md` §2.118). Add the job network below anyway: it keeps a job off the router's private address and the rest of that segment. Many routers also answer on their public address from inside; step 4 of the option checks that.
   - **If you can't give the machine a network of its own,** give the job one: see "Option: a job network with drop rules" after these steps.
3. Add the dataset disk and mount it at `/srv/bench`:
   1. List the disks: `lsblk -o NAME,SIZE,MODEL,MOUNTPOINT`. Find the new, empty disk by its **size and model**, and check it has no mount point. It's usually `nvme1n1` on a PC, or `vdb` or `sdb` in a virtual machine.
   2. Format it, using the name you found in place of `nvme1n1`:
      ```sh
      sudo mkfs.ext4 -L bench /dev/nvme1n1
      ```
      > **Warning:** this erases the whole disk. Check the name twice: picking the system disk destroys the machine's install.
   3. Mount it now and at every start:
      ```sh
      sudo mkdir -p /srv/bench
      echo 'LABEL=bench /srv/bench ext4 defaults,nofail 0 2' | sudo tee -a /etc/fstab
      sudo mount -a
      # The container's user (step 2) has uid 1001.
      sudo chown 1001:1001 /srv/bench
      ```
   - **In a virtual machine:** add a second virtual disk of at least 100 GB in your hypervisor first, stored on the host's NVMe drive, then follow the same steps.
   - **One disk only:** don't format anything. Make `/srv/bench` a folder on the system disk, and check it has at least 100 GB free. A hostile job could then fill the system disk; a partition of its own avoids that:
     ```sh
     sudo mkdir -p /srv/bench && sudo chown 1001:1001 /srv/bench
     df -h /srv/bench
     ```
   - **Undo:** remove the `LABEL=bench` line from `/etc/fstab` and run `sudo umount /srv/bench`.

   **Result:** `df -h /srv/bench` shows the new disk's size.
4. Install Docker from Ubuntu's packages: `sudo apt install docker.io`. Each job will run in a new container that is deleted afterwards (step 2).

**Result:** from the machine, `curl -sI https://github.com` answers, and `ping` to your router's address or your NAS fails.

**Why it matters:** if a hostile job ever runs, this is everything it can touch. With no credentials (unless you use automatic restarts) and no route to your network, the most it can do is waste the machine's time or tamper with benchmark numbers.

### Option: a job network with drop rules

Use this when the machine can't have a network of its own (point 2), or on top of one. Each job's container joins a Docker network, `bench-net`, that reaches the internet and nothing at a private address.

1. Create the network. Leave IPv6 off, Docker's default:
   ```sh
   sudo docker network create --driver bridge -o com.docker.network.bridge.name=br-bench bench-net
   ```
2. Create `/usr/local/sbin/bench-net-rules` (root:root, mode 0755). It drops traffic from the job network to private ranges, to the machine itself, and all of its IPv6:
   ```bash
   #!/bin/bash
   # Keeps the bench job network (br-bench) off private addresses and the host.
   set -euo pipefail
   BR=br-bench
   add() { local t=$1; shift; "$t" -C "$@" 2>/dev/null || "$t" -I "$@"; }
   for net in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 169.254.0.0/16 100.64.0.0/10; do
     add iptables DOCKER-USER -i "$BR" -d "$net" -j DROP
   done
   add iptables INPUT -i "$BR" -j DROP
   add ip6tables FORWARD -i "$BR" -j DROP
   add ip6tables INPUT -i "$BR" -j DROP
   ```
   The `INPUT` rule doesn't stop Docker's own name service inside the container, so it needs no exception.
3. Run the rules at every start, after Docker, with `/etc/systemd/system/bench-net-rules.service`:
   ```ini
   [Unit]
   Description=Drop rules for the bench job network
   After=docker.service
   Requires=docker.service

   [Service]
   Type=oneshot
   RemainAfterExit=yes
   ExecStart=/usr/local/sbin/bench-net-rules

   [Install]
   WantedBy=multi-user.target
   ```
   Then `sudo systemctl daemon-reload && sudo systemctl enable --now bench-net-rules`.
4. Once step 2's image is built, check from a throwaway container. Use your router's address in place of `<router>`, and a port that answers from another PC, such as its admin page's (otherwise "blocked" proves nothing):
   ```sh
   sudo docker run --rm --network bench-net lodestar-bench-runner bash -c '
     curl -sI https://github.com | head -1
     timeout 5 bash -c "</dev/tcp/<router>/80" && echo "router: REACHABLE" || echo "router: blocked"'
   ```
   **Result:** an `HTTP/2 200` line, then `router: blocked`. Try your NAS or another PC's address the same way.

   Try the router's public address too (its status page shows it). If it answers, add `add iptables DOCKER-USER -i "$BR" -d <public address> -j DROP` to the rules script and run it again. That address can change, so check it again after the router restarts.
- Start every runner with `--network bench-net` (step 2's `start.sh`, or the automatic restarts).
- **Undo:** `sudo systemctl disable --now bench-net-rules`, `sudo docker network rm bench-net`, and restart the machine to clear the rules.

## Step 2 (you): Register the runner as ephemeral

Each job runs in a fresh container that registers itself for **one** job, with only the label and none of GitHub's default labels (`self-hosted`, `linux`, `x64`), so no other workflow can match it by accident.

1. On the machine, create `/srv/bench-runner/Dockerfile`:
   ```dockerfile
   FROM ubuntu:24.04
   ARG RUNNER_VERSION
   ARG RUNNER_SHA256
   # As root: the tools the benchmark builds with, then the runner, checked
   # against its published checksum, and the libraries it needs (ICU among them).
   RUN : "${RUNNER_VERSION:?pass --build-arg RUNNER_VERSION}" \
    && : "${RUNNER_SHA256:?pass --build-arg RUNNER_SHA256}" \
    && apt-get update && apt-get install -y --no-install-recommends \
         build-essential pkg-config curl ca-certificates git python3 \
    && useradd -m -u 1001 runner && mkdir -p /bench /home/runner/actions-runner \
    && cd /home/runner/actions-runner \
    && curl -fsSLo runner.tar.gz \
         "https://github.com/actions/runner/releases/download/v${RUNNER_VERSION}/actions-runner-linux-x64-${RUNNER_VERSION}.tar.gz" \
    && echo "${RUNNER_SHA256}  runner.tar.gz" | sha256sum -c - \
    && tar xzf runner.tar.gz && rm runner.tar.gz \
    && ./bin/installdependencies.sh \
    && chown -R runner:runner /home/runner /bench \
    && rm -rf /var/lib/apt/lists/*
   USER runner
   WORKDIR /home/runner/actions-runner
   ```
2. Find the current runner version and its checksum: open `github.com/actions/runner/releases`, take the newest release's version number (for example `2.330.0`, without the `v`), and copy the **SHA-256** listed in its notes for `actions-runner-linux-x64-<version>.tar.gz`.
3. Build the image with both:
   ```sh
   sudo docker build --progress=plain --build-arg RUNNER_VERSION=<version> --build-arg RUNNER_SHA256=<sha-256> \
     -t lodestar-bench-runner /srv/bench-runner
   ```
   **Result:** the build shows `runner.tar.gz: OK` on the way, and ends with `naming to docker.io/library/lodestar-bench-runner` (or `Successfully tagged lodestar-bench-runner:latest` on older Docker). A checksum mismatch stops the build: don't work around it, check the version and checksum again.
   - Rebuild with the newest version about once a month: GitHub refuses runners that fall too far behind.
4. In GitHub, open **Settings → Actions → Runners → New self-hosted runner**, choose **Linux**, and copy the token from the **Configure** box. It's a short-lived registration token: valid for one hour.
5. Start one job's runner, and paste the token when it asks (it isn't shown):
   ```sh
   sudo docker run --rm -it --security-opt no-new-privileges -v /srv/bench:/bench lodestar-bench-runner bash -c '
     read -rsp "Token: " T; echo
     ./config.sh --url https://github.com/dvortsis/lodestar-v2 --token "$T" \
       --ephemeral --no-default-labels --labels lodestar-bench-10m \
       --name bench-$(date +%s) --unattended && unset T && exec ./run.sh'
   ```
   - `--ephemeral` makes the runner take one job and then remove itself from GitHub. `--rm` deletes the container when it ends, so the next job starts clean. Only `/srv/bench` (the dataset disk) survives.
   - Registering writes the runner's own credentials (`.runner`, `.credentials`, `.credentials_rsaparams`) inside the container. Every job step can read them, but they're good only for this one runner and this one job, and `--rm` deletes them with the container.
   - To leave the runner going during a run that lasts hours, press **Ctrl-P** then **Ctrl-Q**. That detaches your terminal without stopping it. Or start it inside `tmux`.
   - Typing the token at the prompt keeps it out of your shell history, out of the job's process list and out of the container's environment. Never put it on the command line or in an `--env-file`: a job can read both (`/proc/1/cmdline`, `/proc/1/environ`) and use the token to register runners of its own.
   - **With the job network,** save the command as `/srv/bench-runner/start.sh` (root:root, mode 0755) and run `sudo /srv/bench-runner/start.sh`. Its only mount is `/srv/bench`: never `/home`, your data or the Docker socket.
     ```sh
     #!/bin/bash
     # Starts one ephemeral bench runner on the job network. Type the token at the prompt.
     exec docker run --rm -it --network bench-net --security-opt no-new-privileges \
       -v /srv/bench:/bench lodestar-bench-runner bash -c '
       read -rsp "Token: " T; echo
       ./config.sh --url https://github.com/dvortsis/lodestar-v2 --token "$T" \
         --ephemeral --no-default-labels --labels lodestar-bench-10m \
         --name bench-$(date +%s) --unattended && unset T && exec ./run.sh'
     ```

**Result:** **Settings → Actions → Runners** lists `bench-…` as **Idle**, with the single label `lodestar-bench-10m`. After one job it disappears by itself.

**Safe choice:** start runners by hand like this. Nothing on the machine can register a runner without you, so it holds no GitHub credential at all. The weekly run waits in the queue until you start a runner (GitHub cancels a job that waits more than 24 hours).

**Optional, automatic restarts:** see "Optional: automatic restarts" below. It's weaker than the safe choice, because the machine then holds a key that can change the repository's settings.

**Undo:** in **Settings → Actions → Runners**, remove the runner. On the machine, `sudo docker rm -f $(sudo docker ps -aq)`, and wipe `/srv/bench` if you're retiring it.

### Optional: automatic restarts

A root service on the machine fetches a fresh registration token from GitHub's API before each job and starts one ephemeral runner with it. Nobody has to be at the console. The owner chose this for testerbox (`docs/owner-decisions.md` §2.119).

**The risk:** the machine holds a **fine-grained key** with **Administration: read and write** on this repository. Anyone with root on the machine, or a job that escaped its container, could use it to change the repository's settings until you revoke it. Prefer a virtual machine over a bare container host, so an escape is much harder.

**Rules for the key:**
- It lives only in `/etc/lodestar-bench/gh-key` (root, mode 0600).
- It never enters a container, a command line, an environment variable, a log or a message. The two scripts below are the only things that read it.

1. **The save script,** `/usr/local/sbin/lodestar-bench-save-key` (root:root, 0755). You run it at the machine's console with `sudo`. It checks the key against GitHub and prints only `ok` or `fail`:
   ```bash
   #!/bin/bash
   # Saves the benchmark loop's GitHub key, typed at the console. Prints ok or fail.
   set -euo pipefail
   [ "$(id -u)" = 0 ] || { echo "fail: run it with sudo"; exit 1; }
   umask 077
   install -d -m 0700 -o root -g root /etc/lodestar-bench
   read -rsp "Key: " K; echo
   [ -n "$K" ] || { echo fail; exit 1; }
   tmp=$(mktemp /etc/lodestar-bench/.gh-key.XXXXXX)
   trap 'rm -f "$tmp"' EXIT
   printf '%s' "$K" > "$tmp"; unset K
   code=$(printf 'header = "Authorization: Bearer %s"\n' "$(cat "$tmp")" \
     | curl -sS -o /dev/null -w '%{http_code}' -X POST --config - \
         -H 'Accept: application/vnd.github+json' -H 'X-GitHub-Api-Version: 2022-11-28' \
         https://api.github.com/repos/dvortsis/lodestar-v2/actions/runners/registration-token) || code=000
   if [ "$code" = 201 ]; then mv -f "$tmp" /etc/lodestar-bench/gh-key; chmod 600 /etc/lodestar-bench/gh-key; echo ok
   else rm -f "$tmp"; echo "fail (HTTP $code)"; exit 1; fi
   ```
2. **The loop,** `/usr/local/sbin/lodestar-bench-loop` (root:root, 0755). Without the job network, leave out `--network bench-net`:
   ```bash
   #!/bin/bash
   # Keeps one ephemeral 10M benchmark runner registered
   # (docs/operations/bench-runner.md, automatic restarts; owner, 2026-12-16).
   set -uo pipefail
   KEY=/etc/lodestar-bench/gh-key
   PAUSE=/etc/lodestar-bench/paused
   API=https://api.github.com/repos/dvortsis/lodestar-v2/actions/runners/registration-token
   fails=0
   while true; do
     if [ -e "$PAUSE" ]; then sleep 60; continue; fi
     if [ ! -s "$KEY" ]; then echo "no key"; sleep 300; continue; fi
     T=$(printf 'header = "Authorization: Bearer %s"\n' "$(cat "$KEY")" \
         | curl -sS --fail -X POST --config - \
             -H 'Accept: application/vnd.github+json' -H 'X-GitHub-Api-Version: 2022-11-28' "$API" \
         | python3 -I -c 'import json,sys; print(json.load(sys.stdin)["token"])') || T=""
     if [ -z "$T" ]; then
       fails=$((fails + 1)); echo "token fetch failed ($fails)"
       sleep $(( fails < 10 ? 60 * fails : 600 )); continue
     fi
     fails=0
     echo "starting a runner"
     start=$(date +%s)
     printf '%s\n' "$T" | docker run --rm -i --name lodestar-bench-job --network bench-net --security-opt no-new-privileges \
       -v /srv/bench:/bench lodestar-bench-runner bash -c '
         read -r T
         ./config.sh --url https://github.com/dvortsis/lodestar-v2 --token "$T" \
           --ephemeral --no-default-labels --labels lodestar-bench-10m \
           --name bench-$(date +%s) --unattended >/dev/null && unset T && exec ./run.sh'
     rc=$?; unset T
     echo "runner ended (exit $rc)"
     # A runner that ends within 2 minutes didn't register or start: back off.
     if [ $(( $(date +%s) - start )) -lt 120 ]; then sleep 300; fi
   done
   ```
   The token goes to the container on its input, never on its command line or in its environment.
   The fixed name `lodestar-bench-job` keeps it to one runner: if a runner from an earlier loop is still up, Docker refuses a second one and the loop waits.
3. **The service,** `/etc/systemd/system/lodestar-bench-loop.service`. It waits for the job network's rules, so no runner starts before they're in. Without the job network, remove `bench-net-rules.service` from the `After=` and `Requires=` lines:
   ```ini
   [Unit]
   Description=Lodestar 10M benchmark runner loop
   After=docker.service bench-net-rules.service network-online.target
   Wants=network-online.target
   Requires=docker.service bench-net-rules.service

   [Service]
   ExecStart=/usr/local/sbin/lodestar-bench-loop
   Restart=always
   RestartSec=60

   [Install]
   WantedBy=multi-user.target
   ```
4. **In order:**
   1. Install the three files, run `sudo systemctl daemon-reload`, and create the pause file: `sudo install -d -m 0700 -o root -g root /etc/lodestar-bench && sudo touch /etc/lodestar-bench/paused`. Don't enable the service yet.
   2. Take steps 3 and 4 below. Step 4 must be on before the loop ever runs.
   3. In GitHub, open **Settings → Developer settings → Personal access tokens → Fine-grained tokens → Generate new token**. Choose **Only select repositories: lodestar-v2**, the permission **Administration: Read and write**, and an expiry of **90 days**.
   4. At the machine's console, run `sudo lodestar-bench-save-key` and type the key. It must print `ok`.
   5. Run `sudo systemctl enable --now lodestar-bench-loop` and `sudo rm /etc/lodestar-bench/paused`.

   **Result:** `systemctl is-active lodestar-bench-loop` prints `active`, the loop's journal ends with `starting a runner`, and **Settings → Actions → Runners** lists `bench-…` as **Idle**.

**Pausing.** Benchmark numbers mean nothing while the machine does other heavy work, such as a restore, an import, a build or a crawl.
- Before it, run `sudo touch /etc/lodestar-bench/paused`. Then, if a runner is up and idle (`sudo docker top lodestar-bench-job` shows no `Runner.Worker`), stop it with `sudo docker stop lodestar-bench-job`. A runner that's running a job is left to finish.
- Afterwards, `sudo rm /etc/lodestar-bench/paused`. A queued job waits until the loop resumes.

**Rotating and revoking the key:**
- Type the key only at the machine's console, into the save script. Never paste it into a chat, a message or an AI session, including one running on the machine.
- At 90 days, make a new key the same way and run `sudo lodestar-bench-save-key` again.
- If the machine is ever suspected of compromise, revoke the key in GitHub first (**Settings → Developer settings → Personal access tokens → Fine-grained tokens**).
- **Undo:** `sudo systemctl disable --now lodestar-bench-loop`, `sudo rm -r /etc/lodestar-bench`, and revoke the key.

## Step 3 (you): Protect release branches

The benchmark runs on pushes to release lines: branches named like `release/v1.0` or `release/v0.5.1`. The backport branches that sessions push under `release/` (such as `release/rc4-docs` or `release/v052-rc1`) don't match, so they never start it.

**What this does and doesn't stop:** Claude sessions push with your GitHub account, and you are on the bypass list, so the ruleset doesn't stop them. It stops anyone else with write access. Sessions are covered by the other safeguards: the isolated machine, `runner-guard` and the rule that only the bench workflow names the label.

1. Open **Settings → Rules → Rulesets → New ruleset → New branch ruleset**.
2. Name it `release branches`, set **Enforcement status** to **Active**, and leave the bypass list empty except for yourself (**Repository admin**).
3. Under **Target branches**, choose **Add target → Include by pattern** and enter `release/v*.*`. Add a second pattern, `release/v*.*.*`. They need a dot after the version number, so they cover at least the branches the workflow runs on (`release/v1.0`, `release/v0.5.1`), and not `release/v052-rc1`.
4. Tick **Restrict creations**, **Restrict updates**, **Restrict deletions** and **Block force pushes**.
5. Select **Create**.

**Result:** the ruleset lists both patterns as **Active**. A collaborator who tries `git push origin HEAD:release/v9.9` is refused.

**Recommended: make `runner-guard` a required check.** In the `main` ruleset, under **Require status checks to pass**, add `runner-guard`. Otherwise a pull request can merge while the guard is red, because only `ci-ok` is required today. The trade-off: every pull request waits for one more check, about a minute.
- **Its limit:** a pull request runs its own workflows and its own copy of the guard, so the guard is a tripwire, not a wall.
- **Who reviews the risky files:** you no longer review code changes (`docs/owner-decisions.md` §2.99). Instead, the runner gives each of these a fresh review and a `/security-review` before it merges:
  - any change to `.github/workflows/ci.yml`;
  - any new or changed file in `.github/scripts/`, including `CHAIN_BEFORE_SHA256` in `runner_guard.py`;
  - any change to `.github/workflows/runner-guard.yml` or `.github/workflows/bench-10m.yml`;
  - any new or changed file in `docs/operations/imports/pilots/smoke/`;
  - any new Python file at the top of the repository.

  Changes to `runner_guard.py`, `runner-guard.yml` and `bench-10m.yml` land in small pull requests of their own, so each is easy to check.

**Undo:** set the ruleset's **Enforcement status** to **Disabled**, or delete it.

## Step 4 (you): Require approval for outside contributors

1. Open **Settings → Actions → General**.
2. Under **Approval for running fork pull request workflows from contributors**, choose **Require approval for all external contributors** (older wording: "all outside collaborators").
3. Select **Save**.

**Result:** a pull request from someone else's fork shows **Approve and run workflows** and runs nothing until you approve it.

**The rule: while the bench runner is registered, don't approve any fork pull request's workflow run.** A fork's change to almost any file that CI runs (a test, a script, not only `.github/`) can make a workflow reach the bench machine, and you can't check all of that by eye. To test a contributor's change, copy it to a branch of your own after reading it.

**Why it matters:** this is the only safeguard against strangers. Without it, a first-time contributor's pull request could run a workflow that names the label.

## Step 5 (together): The first run

1. Start a runner (step 2, points 4 and 5), or let the automatic restarts start one.
2. Open **Actions → Bench 10M → Run workflow**, keep **Branch: main**, tick **Run only the smoke step**, and select **Run workflow**.
3. Wait a few minutes. The smoke step builds a 20,000-torrent dataset in the job's own folder, runs both tools on it, and starts the ingest benchmark once in its short form.
4. Then start a new runner and run it again **without** the tick. This is the full run. It builds the 10M dataset on `/srv/bench` when it can't use the one that's there.

**Which run to start, and how long it takes** (testerbox, a SATA disk; the first full run there was on 2026-12-28):

| Run | Boxes to tick | What it does | Time |
|---|---|---|---|
| Smoke | **Run only the smoke step** | Proves the machine and the tools work, on 20,000 torrents | About 10 min |
| Full, on a new dataset | none | Builds the dataset, then measures everything | 3 h 57 min (measured) |
| Full, on the kept dataset | none | Measures everything | Under 1½ h, by the same run's figures |
| Search only | **Run only the search speeds…** | Repeats the search part, as shipped, on the kept dataset | Under 1 h, by the same run's figures |

- **A full run uses the kept dataset only when it matches the line in `bench/datasets/10m.digest`.** Otherwise it builds a new one.
- **When the line has to change, the run's summary says so:** it has a heading **Commit this line as `bench/datasets/10m.digest`** with the exact line. The runner commits it in a pull request. Until then, every full run builds the dataset again.
- **A new search index format changes the line too.** The run then keeps the dataset and builds only its search index again (about an hour). If the run is stopped before its step **dataset digest** has ended, the next full run builds the whole dataset again. Once the new line is committed, the next run uses it as it is.
- **Search only never builds or deletes the dataset.** If the kept dataset doesn't match the line, or its index has another format, it stops with an error and leaves the dataset alone. Start a full run then. Don't tick both boxes: the job refuses that.

**What a pass looks like:**
- The job **bench 10M (dedicated runner)** is green, and the summary's first line says **the rows that gate 1.0 all passed**. If some rows have no figure, the line says how many, and they're listed below it. The runner reads those.
- The summary's table has one row per report. `size.json` and `search.json` say **pass** or **incomplete** (some rows have no figure). `ingest.json` has to say **pass**: all its limits can be judged on this machine.
- `size-low.json` and `search-low.json` say **(reported only)**: low-resource mode doesn't gate 1.0, so any verdict there is fine.
- The three smoke rows say **(not gated)**. The smoke `size-report` row shows **fail (not gated)** for the per-torrent size rows: 20,000 torrents are too few for those budgets. That's expected; the smoke step only proves the tools run.
- **Queries cut short,** if the summary lists any, are searches the server would have stopped at its time limit. They count at least as slow as that limit, so a row that passes with some of them still passes. The runner reads them before calling the search part done.
- **Memory while searching** is explained in [the benchmark's sheet](v1-testerbox/bench.md#the-memory-rows).
- The artifact **bench-10m-‹commit›** holds the JSON reports (after a search-only run just `search.json`; otherwise `smoke-size.json`, `smoke-search.json`, `smoke-ingest.json`, and after a full run `size.json`, `size-low.json`, `search.json`, `search-low.json`, `ingest.json`). They're kept 90 days.

Tell the runner when the smoke run passes: that's the `bench-runner` condition the 1.0 10M gate waits for.

## What a job can leave behind

Only the dataset disk persists. A hostile job could tamper with the dataset there. It holds no secrets, so the damage is limited to wrong benchmark numbers. With automatic restarts, the key sits on the machine outside every container; only an escape from the container reaches it. A run reuses the dataset only when its digest line matches the committed one. The line holds the dataset's key and store schema version, and a SHA-256 of the manifest, the store's schema and every row of every table (once SQLite's integrity check passes), and every file in the search index. It doesn't cover the store file's own bytes, such as its free pages. The run also checks that the index covers every torrent. Anything else, including a change to the generator or the store's schema, means a fresh build. If you ever suspect tampering, delete `/srv/bench/dataset-10m` and the next run rebuilds it.

## Troubleshooting

| What you see | What to do |
|---|---|
| The job waits with **Waiting for a runner to pick up this job** | Start a runner (step 2). Check that its label is exactly `lodestar-bench-10m`. With automatic restarts, check that `/etc/lodestar-bench/paused` is gone and read the loop's journal (`journalctl -u lodestar-bench-loop`). |
| In the job network's check, `curl` can't resolve `github.com` | The machine's name server may be at a private address the drop rules block. Set `"dns"` in `/etc/docker/daemon.json` to a public resolver, then restart Docker. |
| The loop's journal repeats `token fetch failed` | The key has expired or been revoked. Make a new one and run `sudo lodestar-bench-save-key`. |
| `/bench isn't mounted` | Run the container with `-v /srv/bench:/bench`, and check `/srv/bench` is owned by uid 1001, the container's user (`sudo chown 1001:1001 /srv/bench`). |
| `The dataset doesn't match bench/datasets/10m.digest: building a fresh one` | Expected after a generator or schema change, once the committed digest line changes, and after any rebuild until the runner commits the new dataset's line (each build has its own). The run takes about four hours. |
| `The kept library doesn't match bench/datasets/10m.digest. Nothing was measured, and the library is as it was` | A search-only run found another dataset than the committed one. Start a full run with both boxes unticked, and have the runner commit the line its summary shows. |
| `has no index in this build's format` | A search-only run after the search index format changed. Start a full run: it builds the index again and shows the new line to commit. |
| `No bench/datasets/10m.digest yet: building a fresh dataset` | Expected until the runner commits the digest line. Every full run takes about four hours until then. |
| The build stops at `curl` with `404` | The version was typed with its leading `v`, or doesn't exist. Use the number alone, for example `2.330.0`. |
| `config.sh` stops with `Couldn't find a valid ICU package` | The image was built without `installdependencies.sh`. Rebuild it from the Dockerfile above. |
| `is not empty and has no dataset.json`, or `holds something other than a bench dataset; it's never deleted` | Something else is in `/srv/bench/dataset-10m`, or a machine crash interrupted a build's first step. The job never deletes what it didn't build: check the folder, then delete or move it yourself. |
| The `runner-guard` check fails on a pull request | A workflow names the label or could reach a self-hosted runner. Tell the runner, and don't merge it. |
