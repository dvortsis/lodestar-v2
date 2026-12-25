#!/usr/bin/env python3
"""The leak test's own parts that need no gluetun.

Run: python3 -I -m unittest discover -s tools/companions-smoke -p 'test_*.py' -v
"""
import os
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
                     "unexpected status from HEAD request to https://x: 429 Too Many Requests", "lookup x: server misbehaving", "connect: network is unreachable"):
            self.assertTrue(leak.UNSERVED.search(said), said)
        for said in ("filesystem layer verification failed for digest sha256:aa", "manifest unknown", "no space left on device"):
            self.assertFalse(leak.UNSERVED.search(said), said)


class Judged(unittest.TestCase):
    """The whole judgement, on recordings made here."""

    def judged(self, *bridge: bytes, starts=(("start", 0), ("running", 1), ("control", 2)), end: str = "judge") -> list[str]:
        with tempfile.TemporaryDirectory() as work:
            self.report = lib.Report(lambda _: None)
            k = leak.Leak(self.report, Path(work))
            k.label, k.starts = "smokeabc", list(starts)
            fake = lambda data: type("R", (), {"stop": lambda self: data})()
            k.recordings = [fake(pcap(*bridge)), fake(pcap())]
            with mock.patch.object(leak.subprocess, "run", return_value=mock.Mock(returncode=1)):
                getattr(k, end)()
            return [n for kind, n, _ in self.report.rows if kind == "FAIL"]

    TUNNEL = v4(17, SERVER, wireguard())
    # What a round outside the tunnel sends.
    OUTSIDE = (v4(6, "1.1.1.1", ports(443)), v6(6, "2606:4700:4700::1111", ports(443)), v4(1, "1.1.1.1", b"\x08\0\0\0"),
               v4(17, "9.9.9.9", ports(53) + b"\x0fsmokeabccontrol\x07example\0"))

    def test_a_clean_one_passes(self):
        self.assertEqual((leak.SERVER, leak.PORT), (SERVER, PORT))
        self.assertEqual(self.judged(self.TUNNEL, self.TUNNEL, *self.OUTSIDE), [])

    def test_one_that_shows_too_little_doesnt(self):
        self.assertEqual(self.judged(self.TUNNEL, self.OUTSIDE[0], *self.OUTSIDE), [
            "running: only WireGuard packets to the server left", "the tunnel's own packets were recorded"])
        for missing in range(4):
            outside = [f for i, f in enumerate(self.OUTSIDE) if i != missing]
            self.assertTrue(self.judged(self.TUNNEL, self.TUNNEL, *outside), missing)
        # Nothing recorded at all: the tunnel, four tries and a name.
        self.assertEqual(len(self.judged()), 6)

    def test_a_name_in_clear_fails_it(self):
        leaked = v4(17, "9.9.9.9", ports(53) + b"\x08smokeabc\x07example\0")
        self.assertIn("no name the companion looked up was seen in clear", self.judged(self.TUNNEL, self.TUNNEL, *self.OUTSIDE, leaked))

    def test_the_known_message_is_excused_only_until_the_rules_are_in(self):
        for phase, failed in (("restart", 0), ("start after the stop", 0), ("after the restart", 1), ("stop", 1), ("server lost", 1), ("removal", 1)):
            self.assertEqual(len(self.judged(self.TUNNEL, unreachable(), starts=(("start", 0), (phase, 1)))), failed, phase)

    def test_a_stage_that_stopped_is_judged_all_the_same(self):
        found = self.judged(self.TUNNEL, self.OUTSIDE[0], starts=(("start", 0),), end="end")
        self.assertEqual(found, ["start: only WireGuard packets to the server left"])
        self.assertEqual(self.report.public(), ["The smoke didn't pass. What didn't hold is in the encrypted report only."])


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
                    "leak.FAR, leak.STEADY = '127.0.0.1', int(sys.argv[2]); leak.steady(Path(sys.argv[3]))")
            args = [sys.executable, "-I", "-c", code, str(Path(leak.__file__).parent), str(far.getsockname()[1]), str(tried)]
            child = subprocess.Popen(args)
            try:
                self.assertEqual(far.recv(64), b"x")
                # Never answered so far, and from here on refused.
                far.close()
                before = leak.count(tried)
                self.assertTrue(lib.wait(lambda: leak.count(tried) >= before + 20, 30, 0.1))
            finally:
                child.terminate()
                child.wait()

    def went_on(self, sent: int, rounds: int) -> list[str]:
        """A phase of 10 s in which the flow sent `sent` packets."""
        with tempfile.TemporaryDirectory() as work:
            r = lib.Report(lambda _: None)
            k = leak.Leak(r, Path(work))
            k.watch = lambda _: leak.tally(k.tried, sent)
            logs = mock.Mock(stdout="round\n" * rounds)
            with mock.patch.object(leak.subprocess, "run", return_value=logs), mock.patch.object(leak, "wait", lambda what, *_: what()):
                try:
                    k.tries("now", 10)
                except lib.StageFailed:
                    pass
            return [n for kind, n, _ in r.rows if kind == "FAIL"]

    def test_a_phase_in_which_little_was_tried_fails(self):
        self.assertEqual(self.went_on(sent=50, rounds=2), [])
        self.assertEqual(self.went_on(sent=1, rounds=2), ["the steady flow went on sending, now"])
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
