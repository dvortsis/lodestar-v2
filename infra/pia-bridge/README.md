# PIA delivery (OP-2b)

The owner's PIA broker, made unattended: `fleet.yml`'s `deliver-pia` job delivers the dedicated test PIA login to the fleet's Linodes over SSH, and a committed step on each VM turns it into a root-only WireGuard configuration for gluetun. The Linodes get no AWS credentials, and the operator never sees the login.

Plan: `docs/plan/2026-11-08-cloud-operator.md` §3–§4. Decisions: `docs/decisions/2026-11-09-OP-2b.md`.

| File | What it is |
|---|---|
| `deliver.py` | The `deliver-pia` job's program: the gates again, `fleet.json` (targets and pinned host keys), the two secrets, the job's own firewall `/32`, SSH with the step on stdin, and the `/run` clean check |
| `vm/pia-wireguard.sh` | The VM step: PIA's manual-connections flow, `wg0.conf` written root-only, and the login deleted in an EXIT/HUP trap |
| `vm/pia-ca.rsa.4096.crt` | PIA's CA (from `github.com/pia-foss/manual-connections`), pinned by a test |
| `vm/tunnel-watch.py` | Round 1's tunnel watcher (X-cr-round1-tunnel): one per arm on the experiment host. It restores a peer PIA dropped, in place on the same server, with no container restart |
| `tests/` | Fakes for S3, the Linode firewall API, the Actions API and SSH; the VM step against stub `curl` and `wg`; one end-to-end run of the real bootstrap and step; the watcher against a simulated gluetun and PIA, a local TLS PIA, stub host tools and one real-time restore |

**Reading a failure by hand.** `deliver-pia` discards the step's output, so only its exit code reaches the job. Run by hand, two stages also print one line to stderr: stage 13 which check failed, with the rejected certificate name (it must be a DNS hostname; capitals are allowed and lowercased), and stage 15 addKey's HTTP status (`000` for no reply) with PIA's `status` and `message`. Both lines are cut short and stripped of control characters, and neither prints the token, the key or PIA's reply.

## The tunnel watcher (round 1)
PIA can stop accepting a WireGuard key at any time. gluetun reads `wg0.conf` only when its container starts, and round 1 never restarts a stack mid-day, so a lost peer used to end the arm's day. `vm/tunnel-watch.py` watches each arm's `wg0` from the host every 2 s.
- **The trigger:** nothing received for 10 s while traffic goes out, or a handshake 130 s old.
- **The restore:**
  - It re-registers the arm's key with PIA's addKey on the same server, from the host's own network. It tries the current key first, then a fresh one.
  - It swaps the new peer into gluetun through gluetun's control server, over the arm namespace's loopback. Only gluetun's VPN loop restarts.
  - It rewrites `wg0.conf` to match.
- **The record:** each event and an hourly summary go to the arm's `tunnel-events-<arm>.jsonl` in the day folder. They carry times, outcomes and gaps, never an address, key, token or PIA reply.

Decisions: `docs/decisions/2026-12-04-X-cr-round1-tunnel.md`.

| Command | What it does |
|---|---|
| `auth-file --stack DIR` | Writes `DIR/secrets/gluetun-auth.toml` (root 0600): gluetun's control-server role, which may only change the VPN settings. Bring the stack up with `LODESTAR_GLUETUN_AUTH` set to that file's full path |
| `check --arm A --stack DIR --login F` | Checks everything the watcher needs and changes nothing |
| `drill ... --events F` | Registers a fresh key and swaps it in now: a deliberate restore, at day start before the leak tests |
| `watch ... --events F` | Runs until the arm's gluetun stops |

`--token F` (a token file written at day start) can replace `--login F` (the kept login, `{"username", "password"}`). Either must be a root-owned file with mode 0600. Neither goes in the repo or the round's folder.

The watcher refuses to start if `wg` (wireguard-tools) is missing, or if the arm's `wg0` isn't kernel WireGuard. Only one `drill` or `watch` runs per arm at a time (a lock in the stack's `secrets/`). Run `watch` under a supervisor that restarts it on a crash, for example `systemd-run --unit=tunnel-watch-a -p Restart=on-failure …`.

Run the tests with `infra/fleet/run_tests.sh` (CI's infra job runs it). Nothing here calls a network in a test. Every change here gets a fresh Opus review and a `/security-review` (plan §3).
