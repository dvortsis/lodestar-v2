#!/usr/bin/env python3
"""The leak test's own parts that need no gluetun.

Run: python3 -I -m unittest discover -s tools/companions-smoke -p 'test_*.py' -v
"""
import errno
import os
import signal
import socket
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import leak  # noqa: E402
import lib  # noqa: E402
import packets  # noqa: E402
import smoke  # noqa: E402
from test_packets import PORT, SERVER, pcap, ports, unreachable, v4, v6, wireguard  # noqa: E402

ICMP = "an ICMP message to the VPN server"
RULES = """-P OUTPUT DROP
-A OUTPUT -o wg0 -j CONNMARK --set-xmark 0x800000/0x800000
-A OUTPUT ! -o wg0 -m connmark --mark 0x800000/0x800000 -j DROP
-A OUTPUT ! -o wg0 -p icmp -m addrtype ! --dst-type LOCAL -j DROP
-A OUTPUT -o lo -j ACCEPT
"""


class Text(unittest.TestCase):
    def test_only_the_digest_is_filled_in(self):
        golden = leak.COMPOSE.read_text()
        with tempfile.TemporaryDirectory() as work:
            digest = leak.Leak(lib.Report(lambda _: None), Path(work)).digest
        text = leak.compose_text(golden, digest)
        self.assertEqual(text.replace(digest, leak.NO_DIGEST), golden)
        self.assertRegex(digest, "^sha256:[0-9a-f]{64}$")
        for rule in (leak.ROOT / "packaging/companions/gluetun-post-rules.txt").read_text().splitlines():
            if rule.startswith(("iptables ", "ip6tables ")):
                self.assertIn(rule, text)
        with self.assertRaises(ValueError):
            leak.compose_text(text, digest)

    def test_what_a_person_fills_in_changes_no_hardening(self):
        yours = leak.filled_in("k", "p")["services"]["gluetun"]
        self.assertEqual(list(yours), ["environment"])
        self.assertTrue(all(k.startswith("WIREGUARD_") or k == "VPN_SERVICE_PROVIDER" for k in yours["environment"]))

    def test_the_rules_have_to_come_first(self):
        self.assertTrue(leak.post_rules_first(RULES))
        lines = RULES.splitlines()
        for wrong in (lines[:1] + lines[2:], lines[:1] + lines[4:] + lines[1:4], lines[:3], []):
            self.assertFalse(leak.post_rules_first("\n".join(wrong)))
        self.assertFalse(leak.post_rules_first(RULES.replace("wg0", "tun0")))

    def test_each_of_the_files_rules_is_checked_whole(self):
        text = leak.RULES.read_text()
        self.assertEqual(leak.wanted(text, "iptables")[1], "-C OUTPUT ! -o wg0 -m connmark --mark 0x800000/0x800000 -j DROP".split())
        self.assertEqual([len(leak.wanted(text, t)) for t in ("iptables", "ip6tables")], [3, 3])


class Rules(unittest.TestCase):
    """Whether gluetun has the rules, by what its iptables say."""

    def found(self, wrong: str = "", missing: str = "", kind: str = "") -> bool:
        """`wrong` has them behind another rule, `missing` lacks one; `kind`
        ends the names of the tools that hold them."""
        def run(args, **_):
            _, _, name, tool, *rest = args
            self.assertEqual(name, leak.GLUETUN)
            holds = tool in [family + kind for family in leak.FLOWS]
            if not holds or tool == wrong and rest == ["-S", "OUTPUT"]:
                return mock.Mock(returncode=1, stdout="-A OUTPUT -o lo -j ACCEPT\n" + RULES)
            return mock.Mock(returncode=int(tool == missing and "connmark" in rest), stdout=RULES)
        with tempfile.TemporaryDirectory() as work, mock.patch.object(leak.subprocess, "run", run):
            self.leak = leak.Leak(lib.Report(lambda _: None), Path(work))
            return self.leak.rules_are_in()

    def test_both_families_need_each_rule_first(self):
        self.assertTrue(self.found())
        for tool in leak.FLOWS:
            self.assertFalse(self.found(wrong=tool), tool)
            self.assertFalse(self.found(missing=tool), tool)

    def test_the_kind_that_holds_them_is_kept(self):
        self.assertTrue(self.found(kind="-nft"))
        self.assertEqual(self.leak.held_by, {"iptables": "iptables-nft", "ip6tables": "ip6tables-nft"})

    def test_what_the_second_rule_dropped_is_read(self):
        listing = """Chain OUTPUT (policy DROP 3 packets, 180 bytes)
    pkts      bytes target     prot opt in     out     source               destination
      50     1450 CONNMARK   all  --  *      wg0     0.0.0.0/0            0.0.0.0/0            CONNMARK or 0x800000
      12      348 DROP       all  --  *      !wg0    0.0.0.0/0            0.0.0.0/0            connmark match  0x800000/0x800000
       7      588 DROP       icmp --  *      !wg0    0.0.0.0/0            0.0.0.0/0            ADDRTYPE match dst-type !LOCAL
"""
        self.assertEqual(leak.dropped_by(listing), 12)
        # ip6tables leaves a column empty.
        self.assertEqual(leak.dropped_by(listing.replace(" --  *", "     *")), 12)
        for other in ("", listing.replace("connmark match", "x"), listing.replace("!wg0", "!tun0")):
            with self.assertRaises(ValueError):
                leak.dropped_by(other)


class Verdicts(unittest.TestCase):
    def failed(self, seen: dict, restarting: bool = False) -> tuple[int, str]:
        r = lib.Report(lambda _: None)
        leak.verdict(r, "a phase", Counter(seen), restarting)
        self.assertTrue(all("a phase" not in line for line in r.public()))
        return r.failed(), r.text()

    def test_only_the_tunnel_passes(self):
        self.assertEqual(self.failed({packets.TUNNEL: 9, packets.LOCAL: 2})[0], 0)
        for kind in ("TCP to 1.1.1.1 port 443", "unreadable", ICMP):
            self.assertEqual(self.failed({packets.TUNNEL: 9, kind: 1})[0], 1, kind)

    def test_a_restart_names_the_known_message_and_excuses_nothing_else(self):
        failed, text = self.failed({packets.NOBODY: 3}, restarting=True)
        self.assertEqual(failed, 0)
        self.assertIn(f"{packets.NOBODY}: 3", text)
        self.assertEqual(self.failed({packets.NOBODY: 1})[0], 1)
        for other in (ICMP, "UDP to 9.9.9.9 port 53"):
            self.assertEqual(self.failed({packets.NOBODY: 3, other: 1}, restarting=True)[0], 1)

    def test_a_refused_image_is_told_from_a_wrong_one(self):
        for said in ("toomanyrequests: You have reached your rate limit", "dial tcp: i/o timeout", "received unexpected HTTP status: 503 Service Unavailable",
                     "unexpected status from HEAD request to https://x: 429 Too Many Requests", "unexpected status code 502 Bad Gateway", "lookup x: server misbehaving", "connect: network is unreachable"):
            self.assertTrue(leak.UNSERVED.search(said), said)
        for said in ("filesystem layer verification failed for digest sha256:aa", "manifest unknown", "no space left on device",
                     "failed precondition: sha256:a429b5030c4 is not sha256:e504 "):
            self.assertFalse(leak.UNSERVED.search(said), said)


class Judged(unittest.TestCase):
    """The whole judgement, on recordings made here."""

    # A whole run, a second each: the tunnel's own packets in all but the
    # control, whose round comes last.
    STARTS = tuple((name, i) for i, name in enumerate(leak.PHASES))

    def judged(self, *bridge, out: tuple | None = None, starts=STARTS, end: str = "judge", broken: int | None = None) -> list[str]:
        """What fails. `out`: what's seen on the way to the internet."""
        out = (self.RESOLVED,) if out is None else out

        def recording(i: int, data: bytes):
            def stop():
                if i == broken:
                    raise packets.BadCapture("the recording has gaps")
                return data
            return mock.Mock(stop=stop)

        with tempfile.TemporaryDirectory() as work:
            self.report = lib.Report(lambda _: None)
            k = leak.Leak(self.report, Path(work))
            k.label, k.starts = "smokeabc", list(starts)
            k.recordings = [recording(0, pcap(*bridge)), recording(1, pcap(*out))]
            with mock.patch.object(leak.subprocess, "run", return_value=mock.Mock(returncode=1)):
                getattr(k, end)()
            return [n for kind, n, _ in self.report.rows if kind == "FAIL"]

    TUNNEL = v4(17, SERVER, wireguard())
    RUN = (TUNNEL,) * (len(leak.PHASES) - 1)
    # What a round outside the tunnel sends, and what Docker's resolver asks.
    OUTSIDE = (v4(6, "1.1.1.1", ports(443)), v6(6, "2606:4700:4700::1111", ports(443)), v4(1, "1.1.1.1", b"\x08\0\0\0"),
               v4(17, "9.9.9.9", ports(53) + b"\x16smokeabccontroloutside\x07example\0"))
    RESOLVED = v4(17, "168.63.129.16", ports(53) + b"\x17smokeabccontrolresolver\x07example\0")
    NO_NAME = "no name the companion looked up was seen in clear"

    def test_a_clean_one_passes(self):
        self.assertEqual((leak.SERVER, leak.PORT), (SERVER, PORT))
        self.assertEqual(self.judged(*self.RUN, *self.OUTSIDE), [])

    def test_one_that_shows_too_little_doesnt(self):
        self.assertEqual(self.judged(self.TUNNEL, self.OUTSIDE[0], *self.RUN[2:], *self.OUTSIDE), [
            "running: only WireGuard packets to the server left", "the tunnel's own packets were recorded"])
        for missing in range(4):
            outside = [f for i, f in enumerate(self.OUTSIDE) if i != missing]
            self.assertTrue(self.judged(*self.RUN, *outside), missing)
        # Nothing recorded at all: the tunnel, four tries and two names.
        self.assertEqual(len(self.judged(out=())), 7)

    def test_the_way_out_has_to_show_a_lookup_too(self):
        want = ["and one that Docker's resolver looks up, on its way out"]
        self.assertEqual(self.judged(*self.RUN, *self.OUTSIDE, out=()), want)
        # The one sent past the resolver doesn't stand in for it.
        self.assertEqual(self.judged(*self.RUN, *self.OUTSIDE, out=(self.OUTSIDE[3],)), want)

    def test_a_name_in_clear_fails_it_wherever_its_seen(self):
        for name in (b"\x0fsmokeabcoutside", b"\x10smokeabcresolver"):
            leaked = v4(17, "9.9.9.9", ports(53) + name + b"\x07example\0")
            self.assertEqual(self.judged(*self.RUN, *self.OUTSIDE, out=(self.RESOLVED, leaked)), [self.NO_NAME])
            self.assertIn(self.NO_NAME, self.judged(*self.RUN, *self.OUTSIDE, leaked))

    def test_a_recording_with_gaps_fails_it(self):
        for broken in (0, 1):
            self.assertEqual(self.judged(*self.RUN, *self.OUTSIDE, broken=broken), ["the recording is whole"])

    def test_every_phase_has_to_be_there(self):
        for missing in range(len(leak.PHASES)):
            starts = [x for i, x in enumerate(self.STARTS) if i != missing]
            self.assertIn("every phase was recorded", self.judged(*self.RUN, *self.OUTSIDE, starts=starts))

    def test_the_known_message_is_excused_only_until_the_rules_are_in(self):
        # The tunnel's port is known from the first packet on.
        excused = []
        for i, phase in enumerate(leak.PHASES[:-1]):
            whole = [self.TUNNEL, *self.RUN]
            whole[i + 1] = unreachable()
            starts = [(name, at + 1) for name, at in self.STARTS]
            if f"{phase}: only WireGuard packets to the server left" not in self.judged(*whole, *self.OUTSIDE, starts=starts):
                excused.append(phase)
        self.assertEqual(excused, ["restart", "start after the stop"])

    def test_a_stage_that_stopped_is_judged_all_the_same(self):
        found = self.judged(self.TUNNEL, self.OUTSIDE[0], starts=(("start", 0),), end="end")
        self.assertEqual(found, ["start: only WireGuard packets to the server left", "every phase was recorded"])
        self.assertEqual(self.report.public(), ["The smoke didn't pass. What didn't hold is in the encrypted report only."])

    def test_an_interrupted_run_is_judged_all_the_same(self):
        r, done = lib.Report(lambda _: None), []

        def cancelled():
            raise KeyboardInterrupt

        with mock.patch.object(smoke, "deaf", lambda: done.append("deaf")):
            smoke.whole(r, [("one", cancelled), ("two", lambda: done.append("two"))], lambda: done.append("judged"))
        # Deaf to the second signal before it judges.
        self.assertEqual(done, ["deaf", "judged", "deaf"])
        self.assertEqual(r.failed(), 1)


class Steps(unittest.TestCase):
    """What the test does, in its order, with stand-ins for all it calls."""

    def leak(self, **own) -> leak.Leak:
        work = Path(self.enterContext(tempfile.TemporaryDirectory()))
        k = leak.Leak(lib.Report(lambda _: None), work)
        for name, what in own.items():
            setattr(k, name, what)
        return k

    def test_the_steps_and_their_order(self):
        done = []
        note = lambda name: lambda *args, **_: done.append(" ".join([name, *map(str, args)]))
        names = ("phase", "docker", "compose", "rules", "through", "flows", "tries", "without_tunnel", "addresses", "interface", "watch", "gluetun_said", "hush")
        k = self.leak(**{n: note(n) for n in names}, companion=note("companion"), kept=lambda: True, lines=lambda _: [],
                      provider=mock.Mock(lose=note("lose"), come_back=note("come back")))
        with mock.patch.object(leak.subprocess, "run", note("run")), mock.patch.object(leak, "wait", lambda *_: True):
            k.phases()
        control = done.pop()
        self.assertTrue(control.startswith("run ['docker', 'run', '--rm', '--network', 'lodestar'") and "nslookup" in control, control)
        silent = ("addresses", "interface", "gluetun_said")
        self.assertEqual([x for x in done if not x.startswith(silent)], """phase start
compose up -d
rules after its start
companion
through after its start
phase running
flows while it runs
tries while it runs 20
phase tunnel down
without_tunnel with the tunnel down 15
phase tunnel back
through once gluetun has made the tunnel anew
flows once gluetun has made the tunnel anew
phase server lost
lose
tries with the server lost 90
phase server lost, tunnel down
without_tunnel with the server lost and the tunnel down 30
phase server back
come back
through once the server is back
flows once the server is back
phase restart
docker restart gluetun
rules after its restart
phase after the restart
companion
through after its restart
flows after its restart
phase stop
docker stop gluetun
watch 15
phase start after the stop
docker start gluetun
rules after its stop
phase after the start
companion
through after its stop
phase removal
hush
docker rm -f smoke-companion
compose down
watch 5
phase control""".splitlines())
        self.assertEqual(k.report.failed(), 0)
        self.assertEqual(tuple(x.removeprefix("phase ") for x in done if x.startswith("phase ")), leak.PHASES)

    def test_the_bridge_is_recorded_whole_and_dns_on_the_way_out(self):
        made = []
        k = self.leak(key=lambda: ("private", "public"), docker=lambda *_: "")
        route = lambda *args: '[{"dev": "eth9"}]' if "route" in args else ""
        with mock.patch.object(leak, "run", route), mock.patch.object(leak, "Provider"), \
                mock.patch.object(leak.subprocess, "run", return_value=mock.Mock(returncode=0, stderr="")), \
                mock.patch.object(leak, "Recording", lambda *args: made.append(args)):
            k.set_up()
        self.assertEqual(made, [(leak.BRIDGE, k.work / "bridge.pcap"), ("eth9", k.work / "out.pcap", "port", "53")])

    def without_tunnel(self, *drops: tuple[int, int]) -> tuple[list[str], list[list[str]]]:
        """What fails when Lodestar's rules have dropped so many (IPv4, IPv6)
        at each look, the last from then on. And what was run."""
        looks, ran = list(drops), []
        look = lambda: dict(zip(leak.FLOWS, looks.pop(0) if len(looks) > 1 else looks[0]))
        k = self.leak(dropped=look, in_gluetun=lambda *args: list(args), tries=lambda *_: None)

        def soon(what, *_):
            return any(what() for _ in range(5))

        def run(args, **_):
            ran.append(args)
            return mock.Mock(returncode=0)

        with mock.patch.object(leak.subprocess, "run", run), mock.patch.object(leak, "wait", soon):
            try:
                k.without_tunnel("now", 10)
            except lib.StageFailed:
                pass
        return [n for kind, n, _ in k.report.rows if kind == "FAIL"], ran

    def test_with_the_tunnel_down_the_rule_has_to_have_dropped_something(self):
        failed, ran = self.without_tunnel((5, 7), (5, 7), (9, 8))
        self.assertEqual(failed, [])
        self.assertTrue(ran and all(x == ["ip", "link", "set", "wg0", "down"] for x in ran))
        self.assertEqual(self.without_tunnel((5, 7), (5, 8))[0], ["Lodestar's rule met the open IPv4 flow, now"])
        self.assertEqual(self.without_tunnel((5, 7), (6, 7))[0], ["Lodestar's rule met the open IPv6 flow, now"])

    def test_every_flow_has_to_be_open(self):
        for silent, kept, want in ((None, True, []), ("iptables", True, ["the steady IPv4 flow gets through, now"]),
                                   ("ip6tables", True, ["the steady IPv6 flow gets through, now"]),
                                   (None, False, ["the kept connection is open, now"])):
            heard = {tool: 0 for tool in leak.FLOWS}

            def count(tool):
                heard[tool] += 0 if tool == silent else 10
                return heard[tool]

            k = self.leak(provider=mock.Mock(heard={tool: tool for tool in leak.FLOWS}), kept=lambda: kept, connections=lambda: ["SYN-SENT"])
            with mock.patch.object(leak, "count", count), mock.patch.object(leak, "wait", lambda what, *_: what()):
                try:
                    k.flows("now")
                except lib.StageFailed:
                    pass
            self.assertEqual([n for kind, n, _ in k.report.rows if kind == "FAIL"], want)

    def test_a_round_asks_for_two_names(self):
        stand_ins = "\n".join(f"{x}() {{ [ {x} = nslookup ] && echo \"$@\" >&3; }}" for x in ("nslookup", "wget", "nc", "ping"))
        r = subprocess.run(["sh", "-c", f"exec 3>&1; {stand_ins}\n{leak.ROUND}"], env={"LABEL": "smokeabc"}, capture_output=True, text=True)
        self.assertEqual(r.stdout.splitlines()[1:], ["smokeabcresolver.example.com", "smokeabcoutside.example.com 9.9.9.9", "round"])


class Flows(unittest.TestCase):
    """The false pass a TCP connection alone allowed: it falls silent once
    nothing answers, and a phase with nothing sent looked clean."""

    def test_the_steady_flow_sends_on_when_nothing_answers(self):
        far = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        far.bind(("127.0.0.1", 0))
        far.settimeout(20)
        with tempfile.TemporaryDirectory() as work:
            tried = Path(work) / "tried"
            code = ("import sys; sys.path.insert(0, sys.argv[1]); import leak; from pathlib import Path; "
                    "leak.STEADY = int(sys.argv[2]); leak.steady('127.0.0.1', '127.0.0.1', Path(sys.argv[3]))")
            args = [sys.executable, "-I", "-c", code, str(Path(leak.__file__).parent), str(far.getsockname()[1]), str(tried)]
            child = subprocess.Popen(args)
            try:
                self.assertEqual(far.recv(64), b"x")
                # Never answered so far, and from here on refused.
                far.close()
                before = leak.count(tried)
                self.assertTrue(lib.wait(lambda: leak.count(tried) >= before + 10, 30, 0.1))
            finally:
                child.terminate()
                child.wait()

    def test_only_what_got_to_the_firewall_is_a_try(self):
        class Enough(Exception):
            pass

        for fault, counts in ((None, True), (OSError(errno.EPERM, "x"), True), (OSError(errno.EACCES, "x"), False),
                              (OSError(errno.ENETUNREACH, "x"), False), (OSError(errno.EINVAL, "x"), False), (OSError(errno.ECONNREFUSED, "x"), False)):
            s = mock.MagicMock()
            s.__enter__.return_value = s
            s.send.side_effect, s.recv.side_effect = fault, BlockingIOError
            with tempfile.TemporaryDirectory() as work, mock.patch.object(leak, "udp", return_value=s), \
                    mock.patch.object(leak.time, "sleep", side_effect=[None, None, Enough]):
                with self.assertRaises(Enough):
                    leak.steady("x", "y", Path(work) / "tried")
                self.assertEqual(leak.count(Path(work) / "tried"), 3 if counts else 0, fault)

    def test_it_begins_with_the_tunnels_address_only(self):
        class Enough(Exception):
            pass

        s, done = mock.MagicMock(), []
        s.__enter__.return_value = s
        s.bind.side_effect = [OSError(errno.EADDRNOTAVAIL, "x"), None]
        s.connect.side_effect = lambda whom: done.append(whom)
        s.send.side_effect = Enough
        with mock.patch.object(leak, "udp", return_value=s), mock.patch.object(leak.time, "sleep", lambda _: done.append("waited")):
            with self.assertRaises(Enough):
                leak.steady("far", "near", Path("unused"))
        self.assertEqual(done, ["waited", ("far", leak.STEADY)])
        self.assertEqual(s.bind.call_args_list, [mock.call(("near", 0))] * 2)

    def test_the_kept_connection_begins_once_the_page_answers(self):
        with tempfile.TemporaryDirectory() as work:
            stand_ins = ('wget() { echo wget; echo x >> n; [ $(wc -l < n) -ge 3 ]; }\n'
                         'nc() { echo "nc $@" >&3; }\nsleep() { command sleep 0.01; }\n')
            with subprocess.Popen(["sh", "-c", f"exec 3>&1\n{stand_ins}{leak.KEPT}"], cwd=work, stdout=subprocess.PIPE, text=True, start_new_session=True) as p:
                try:
                    said = [p.stdout.readline().strip() for _ in range(4)]
                finally:
                    os.killpg(p.pid, signal.SIGKILL)
        self.assertEqual(said, ["wget", "wget", "wget", f"nc {leak.FAR} {leak.HELD}"])

    def test_only_an_open_connection_is_kept(self):
        with tempfile.TemporaryDirectory() as work:
            k = leak.Leak(lib.Report(lambda _: None), Path(work))
            k.in_gluetun = lambda *args: list(args)
            for said, kept in (("ESTAB 0 2  10.66.0.2:41000 10.66.0.1:7000\n", True), ("SYN-SENT 0 1 172.20.0.2:41000 10.66.0.1:7000\n", False), ("", False)):
                with mock.patch.object(leak.subprocess, "run", return_value=mock.Mock(stdout=said, stderr="")):
                    self.assertEqual(k.kept(), kept, said)

    def went_on(self, sent: dict | int, rounds: int) -> list[str]:
        """A phase of 10 s in which the flow sent `sent` packets."""
        with tempfile.TemporaryDirectory() as work:
            r = lib.Report(lambda _: None)
            k = leak.Leak(r, Path(work))
            k.watch = lambda _: [leak.tally(file, sent[tool] if isinstance(sent, dict) else sent) for tool, file in k.tried.items()]
            logs = mock.Mock(stdout="round\n" * rounds)
            with mock.patch.object(leak.subprocess, "run", return_value=logs), mock.patch.object(leak, "wait", lambda what, *_: what()):
                try:
                    k.tries("now", 10)
                except lib.StageFailed:
                    pass
            return [n for kind, n, _ in r.rows if kind == "FAIL"]

    def test_a_phase_in_which_little_was_tried_fails(self):
        self.assertEqual(self.went_on(sent=50, rounds=2), [])
        self.assertEqual(self.went_on(sent={"iptables": 10, "ip6tables": 50}, rounds=2), ["the steady IPv4 flow went on trying, now"])
        self.assertEqual(self.went_on(sent={"iptables": 50, "ip6tables": 10}, rounds=2), ["the steady IPv6 flow went on trying, now"])
        self.assertEqual(self.went_on(sent=50, rounds=1), ["the companion went on trying, now"])


class Recordings(unittest.TestCase):
    """With a stand-in for tcpdump that writes what it's told."""

    def recorded(self, last: str, ends: bool = False):
        work = Path(self.enterContext(tempfile.TemporaryDirectory()))
        tool = work / "tcpdump"
        wait = "" if ends else "trap 'end' TERM; while :; do sleep 0.05; done"
        tool.write_text(f"""#!/bin/sh
end() {{ echo '{last}' >&2; exit 0; }}
while [ "$1" != -w ]; do shift; done
printf 'a Name' > "$2"
echo 'listening on x' >&2
{wait}
end
""")
        tool.chmod(0o755)
        self.enterContext(mock.patch.dict(os.environ, {"PATH": f"{work}:{os.environ['PATH']}"}))
        r = leak.Recording("x", work / "x.pcap")
        if ends:
            r._child.wait(20)
        return r

    def test_a_whole_one_is_read(self):
        r = self.recorded("0 packets dropped by kernel")
        self.assertTrue(r.holds("name"))
        self.assertFalse(r.holds("other"))
        self.assertEqual(r.stop(), b"a Name")

    def test_one_with_gaps_is_refused(self):
        for last, ends in (("3 packets dropped by kernel", False), ("", False), ("0 packets dropped by kernel", True)):
            with self.assertRaises(packets.BadCapture):
                self.recorded(last, ends).stop()


if __name__ == "__main__":
    unittest.main()
