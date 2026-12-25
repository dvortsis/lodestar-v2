# X-cmp-real-smoke decisions, part B: gluetun

The leak test of the pinned gluetun image with Lodestar's Compose text. It goes with `2026-12-25-X-cmp-real-smoke.md`, whose rules for the public log and the encrypted report hold here too.

- **A stand-in for the VPN provider** (runner, 2026-12-25): a WireGuard server in a network namespace on the same machine. So the server can be lost and come back when the test says, no provider's login is needed, and the recording is of the whole of it. The run with a real provider is separate, and the runner's.
- **The text is what Lodestar shows people,** from the golden file its template test holds, with only the digest replaced by the catalogue's. The provider's values are in a second file, as someone would fill them in.
- **What passes:** only WireGuard packets to the server leave gluetun's network, judged on its Docker bridge from before the start to after the removal. A packet that can't be read counts as a leak, and a recording with gaps fails.
- **An open flow keeps sending.** The leak the post-rules close is of connections opened through the tunnel, and a TCP one falls silent when nothing answers. So a UDP flow sends five packets a second whatever comes back, and a phase counts only if it did. The tunnel's interface is taken down twice: with the server there and the flow fresh, and with the server lost.
- **The recording is shown to work:** a container outside the tunnel makes one round of the same tries at the end, and each has to be seen.
- **One exception** (runner, 2026-12-25): the kernel's "nobody listens" to the VPN server, already recorded in `2026-11-12-X-gluetun-leak.md`. Only ICMP type 3 code 3, only to the server's own address and about the port the tunnel used, and only from the container being made anew until its rules are in. It's counted in the report. The server already knows the address it comes from.
- **The companion starts once gluetun's rules are in,** not sooner. Lodestar's template waits for longer, until gluetun is healthy. One started before the rules could send outside the tunnel, which is that decision's recorded limit.
- **The container behind gluetun is gluetun's own image** with a small shell loop, so nothing but the pinned image is fetched. The steady flow is a process of the test's, run in gluetun's network.
- **How long each phase is watched is fixed** (90 s with the server lost, for one). Those are the lengths of the observation, not waits for something to happen; what the test waits for has a condition and a deadline.

## Tests
- `tools/companions-smoke/test_packets.py`: each kind of packet by itself, the exception's bounds, and recordings that aren't whole.
- `tools/companions-smoke/test_leak.py`: the text, the rules' order, each verdict, recordings with gaps, and the whole judgement on recordings made in the test, after a stage that stopped too.
