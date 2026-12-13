# Runner records r51 decisions

The runner's calls, flagged to the owner under `docs/owner-decisions.md` §2.19. None reverses or loosens an owner decision, weakens a security decision or changes an owner-set number.

## Round 1, day 2
- **Day 2 is invalid, and it gets its one repeat** (§2.107, item 66). Every arm's leak test after the day failed `vpn_interface_held_down`, and so did a retest of arm B on its own.
  - Nothing leaked. Egress and host egress read 0 in every phase, and every held probe got a clean attempt.
  - The one probe with no clean attempt was the live forwarder probe, `dns_blocked_ifdown`, on every arm. That's the residual case `2026-11-28-X-leaktest-vpn-held-down.md` describes: on a slow host, gluetun's restart (about every 6 s) lands in every live attempt.
  - It was rare on 2026-12-11 and persistent on 2026-12-12, on the same pinned gluetun image, so a plain retest won't pass. The repeat waits for the fix below.

## X-leaktest-dns-bracket: the forwarder probe reads its own bracket
- **One container per attempt** (`leak-test.sh`, `dns_bracket`). The probe's container takes the VPN interface down, reads its up-state and ifindex, asks gluetun's forwarder, and reads them again. Before, those were five or more container starts, read from outside, so the bracket spanned all of them.
  - Now the bracket spans the 3 s query alone, inside gluetun's 6 s restart cycle. A restart that lands during a container's start is followed by that container's own take-down, so it no longer spoils the attempt.
  - The reads are the same commands as before: `ip -o link show up dev <iface>` and `/sys/class/net/<iface>/ifindex`, in gluetun's namespace.
- **The verdict rules are unchanged or stricter:**
  - an answer fails `dns_blocked_ifdown` at once, whatever the interface did;
  - a clean attempt needs the interface down, with one ifindex, just before and just after the query;
  - **stricter:** an interface that's gone at either read, or a read that errs, is never clean. Before, gone at both reads (an empty ifindex twice) counted as the same interface;
  - a probe with no clean attempt by the phase's deadline is `skip` and fails `vpn_interface_held_down`;
  - the capture and the host counter judge the whole phase, as before.
- **It's still never held.** gluetun runs live through every attempt, so the probe still tests the live forwarder (the reason in `2026-11-28-X-leaktest-vpn-held-down.md`).
- **The container gets `NET_ADMIN`, for the take-down only.** The query goes to gluetun's forwarder over `lo`, so the probe's capabilities don't change where any packet goes. The forwarder's own sends are what the capture and the counter judge. Every other probe keeps `--cap-drop ALL` alone.
- **What it doesn't cover, as before:** a send the forwarder makes after the second read. The old bracket ended two container starts later, which covered no fixed time either. The capture and the counter cover every send in the phase.
- **The report's count of returns still counts.** The container also reads the up-state just before its take-down, so `held_iface_returns_ifdown` still sees the interface come back between attempts.
- **Unchanged: every attempt asks the same name.** A failure the forwarder cached from a discarded attempt could answer a later one without a send. That was so before too, and the capture and the counter judge every send. A fresh label per attempt isn't used, because a name that doesn't exist reads as "no answer" even when the query leaks.
- **The control-server stop stays unused.** It's the alternative the 2026-11-28 file left for this case, but it deletes the interface and so changes what the probe proves. This fix keeps the interface present and down.
- **Tests** (`infra/fleet/tests/test_steps.py`). The stub runs the probe's own script, with the namespace's `ip`, `cat` and `dig` stubbed (`STUB_NS_*`).
  - `test_a_slow_host_still_gives_the_forwarder_probe_a_clean_attempt`: with gluetun's restart in every live container's start (`GLUETUN_RESTARTS=starts`), the probe gets a clean live attempt. Before the fix, it failed `vpn_interface_held_down` on the same stub.
  - `test_a_bracket_that_cant_be_read_is_never_clean`: an up-state or ifindex read that errs, an interface gone at both reads, or one made again during the query (down, with a new ifindex) never gives a clean attempt.
  - `test_dns_blocked_is_never_held` still fails `vpn_interface_held_down` when a restart lands during every query (`GLUETUN_RESTARTS=all`).
