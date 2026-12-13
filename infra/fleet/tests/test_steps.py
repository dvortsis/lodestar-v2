"""OP-3a's steps: the control side (remote.py, run.py, act's live `run`), the
committed compose file, and the VM scripts against stubs. No network, no SSH,
no Docker: SSH is a fake and docker, iptables, tcpdump and ip are stub scripts."""

import base64
import io
import json
import os
import re
import signal
import subprocess
import tarfile
import tempfile
import time
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

import yaml

import ancestry
import apply
import fleet
from lock import MemoryStore
from steps import remote, run as steps
from tests.helpers import Clock, FakeGitHub, event_env, make_repo
from tests.test_live import ENV, FakeLinodeAPI, RANGES, backend

VM = Path(steps.__file__).resolve().parent / "vm"
ROOT = Path(__file__).resolve().parents[3]


def _collector_constant(name):
    """A literal from the collector (docs/soak/tools/linux/collect.py), read without
    importing it: SWITCH_ENV is the one list of crawler switches the fleet stack's
    lists are checked against (X-fleet-switch-passthrough)."""
    import ast
    tree = ast.parse((ROOT / "docs/soak/tools/linux/collect.py").read_text())
    for node in tree.body:
        if isinstance(node, ast.Assign) and any(getattr(t, "id", None) == name for t in node.targets):
            value = node.value
            if isinstance(value, ast.Call):  # frozenset((...))
                value = value.args[0]
            return ast.literal_eval(value)
    raise AssertionError(f"collect.py has no {name}")


def switch_env():
    """Every crawler switch's environment variable, from the collector's SWITCH_ENV."""
    return sorted(_collector_constant("SWITCH_ENV").values())


def host_key(n: int) -> str:
    return "ssh-ed25519 " + base64.b64encode(b"\x00\x00\x00\x0bssh-ed25519\x00\x00\x00\x20" + bytes([n]) * 32).decode()


def slot(n=1, **over):
    k = host_key(n)
    return dict({"address": f"203.0.113.{10 + n}", "host_key": k, "fingerprint": apply.fingerprint(k),
                 "firewall_id": str(20 + n), "admin_ipv4": ["203.0.113.4/32"]}, **over)


class Grammar(unittest.TestCase):
    def test_only_grammar_lines_survive(self):
        out = (b"ok tunnel_healthy\n"
               b"fail no_egress_captured\n"
               b"count captured_packets 3\n"
               b"skip host_ipv6\n"
               b"ok exit 203.0.113.9\n"                      # an address after a name
               b"203.0.113.9\n"                             # a bare address
               b"count disk_free_gib 1.5\n"                 # not an integer
               b"count x " + b"9" * 13 + b"\n"              # too long a number
               b"ok " + b"a" * 60 + b"\n"                   # too long a name
               b"\x1b[31mok coloured\x1b[0m\n"              # ANSI escapes
               b"ok Upper\n"                                # outside the vocabulary
               b"ok\ttab\n"
               b"ok dns_up\r\n"                             # a CR before the newline
               b"ok r\xc3\xa9sum\xc3\xa9\n"                 # non-ASCII
               b"ok last_line")                             # no final newline
        self.assertEqual(remote.parse(out), ["ok tunnel_healthy", "fail no_egress_captured",
                                             "count captured_packets 3", "skip host_ipv6", "ok dns_up", "ok last_line"])

    def test_output_is_bounded(self):
        self.assertEqual(len(remote.parse(b"ok a\n" * 10_000)), remote.MAX_LINES)
        self.assertEqual(remote.parse(b"x" * (remote.MAX_OUTPUT + 10) + b"\nok late\n"), [])


class Payload(unittest.TestCase):
    def test_files_and_args(self):
        data = remote.payload({"step.sh": b"echo", "compose.yaml": b"x"}, {"RULES": "a" * 40})
        with tarfile.open(fileobj=io.BytesIO(data)) as tar:
            members = {m.name: m for m in tar.getmembers()}
            self.assertEqual(set(members), {"step.sh", "compose.yaml", "args"})
            self.assertEqual(members["step.sh"].mode, 0o700)
            self.assertEqual(members["compose.yaml"].mode, 0o600)
            self.assertTrue(all(m.uid == 0 and m.gid == 0 for m in members.values()))
            self.assertEqual(tar.extractfile("args").read(), b"RULES=" + b"a" * 40 + b"\n")

    def test_hostile_args_refused(self):
        for k, v in (("RULES", "a b"), ("RULES", "$(id)"), ("RULES", "x\ny"), ("rules", "x"), ("X;Y", "z"),
                     ("RULES", "../../etc"), ("RULES", ""), ("RULES", "A" * 65)):
            with self.subTest(k=k, v=v), self.assertRaises(remote.StepRefused):
                remote.payload({}, {k: v})

    def test_bootstrap_takes_the_vm_lock_first_and_bounds_the_step(self):
        boot = remote.bootstrap(60)
        lines = boot.splitlines()
        self.assertEqual(lines[:4], ["set -eu", "umask 077", "exec 9>/run/lodestar-pia.lock",
                                     "flock -w 60 9 || { echo 'fail vm_busy'; exit 21; }"])
        self.assertIn("trap 'rm -rf -- \"$d\"' EXIT", lines)
        self.assertEqual(lines[-1], 'timeout -s TERM 60 bash "$d/step.sh" "$d"')
        self.assertTrue(remote.remote_command(60).startswith("sudo -n bash -c "))


class Bootstrap(unittest.TestCase):
    """The real bootstrap, run locally with temporary paths (no sudo)."""

    def test_runs_the_step_and_cleans_up_and_waits_on_the_vm_lock(self):
        import fcntl
        tmp = Path(tempfile.mkdtemp())
        self.addCleanup(subprocess.run, ["rm", "-rf", str(tmp)])
        run_dir, lock = tmp / "lodestar-step", tmp / "lodestar-pia.lock"
        step = b'#!/usr/bin/env bash\necho "ok ran"\necho "203.0.113.9"\ntest -s "$1/args" || echo "fail args"\n'

        def boot():
            r = subprocess.run(["bash", "-c", remote.bootstrap(30, str(run_dir), str(lock))],
                               input=remote.payload({"step.sh": step}, {"X": "y"}), capture_output=True, timeout=60)
            return r.returncode, remote.parse(r.stdout)
        self.assertEqual(boot(), (0, ["ok ran"]))
        self.assertFalse(run_dir.exists())
        with open(lock, "w") as held, mock.patch.object(remote, "FLOCK_WAIT", 1):
            fcntl.flock(held, fcntl.LOCK_EX)  # a delivery (or another step) holds the VM
            self.assertEqual(boot(), (remote.BUSY_VM, ["fail vm_busy"]))
        self.assertFalse(run_dir.exists())


class Target(unittest.TestCase):
    def test_shapes(self):
        remote.check_target(slot(), apply.fingerprint)
        for name, bad in {"hostname": slot(address="vm.example"), "loopback": slot(address="127.0.0.1"),
                          "reserved": slot(address="240.0.0.1"), "multicast": slot(address="224.0.0.1"),
                          "link-local": slot(address="169.254.1.1"), "leading zero": slot(address="203.0.113.011"),
                          "two lines": slot(host_key=host_key(1) + "\n* " + host_key(2)),
                          "swapped key": slot(host_key=host_key(2)),
                          "garbage key": slot(host_key="ssh-ed25519 AAAA", fingerprint="x")}.items():
            with self.subTest(name), self.assertRaises(remote.StepRefused):
                remote.check_target(bad, apply.fingerprint)


class FakeBackend:
    def __init__(self, open_error=None, close_error=None):
        self.calls, self.open_error, self.close_error = [], open_error, close_error

    def set_job_rules(self, fleet_doc, run, attempt, cidr, fence):
        self.calls.append((run, attempt, cidr))
        fence()
        err = self.open_error if cidr else self.close_error
        if err:
            raise err


class RunStep(unittest.TestCase):
    def setUp(self):
        self.fleet = {"commit": "a" * 40, "roles": {"main": slot(1), "worker": slot(2)}}
        self.emitted, self.ssh_calls, self.slept = [], [], []
        self.now = 1000.0  # a fake monotonic clock: sleeping advances it, nothing waits
        self.files = mock.patch.object(steps, "step_files", return_value={"step.sh": b"echo"})
        self.files.start()
        self.addCleanup(self.files.stop)

    def ssh(self, rc=0, out=b"ok a\nok b\nfail c\ncount n 4\n203.0.113.11\n"):
        def call(argv, data, timeout):
            self.ssh_calls.append((argv, data, timeout))
            return rc, out
        return call

    def go(self, b=None, ssh=None, ip="198.51.100.7\n", step="vm-status", vm="main", **env):
        self.b = b or FakeBackend()
        return steps.run_step({"FLEET_SSH_KEY": "KEYLINE1\nKEYLINE2", **env}, self.b, self.fleet, step, vm, "42-1",
                              lambda: None, ssh=ssh or self.ssh(), my_ip=lambda: ip, emit=self.emitted.append,
                              repo=".", fingerprint=apply.fingerprint, sleep=self.sleep, monotonic=lambda: self.now)

    def sleep(self, s):
        self.slept.append(s)
        self.now += s

    def test_happy_path(self):
        line = self.go()
        steps.step_files.assert_called_once_with("vm-status", "a" * 40, ".")  # the fleet's pinned commit
        self.assertEqual(line, "done; 2 ok; failed: c; n 4")
        self.assertEqual(self.b.calls, [("42", "1", "198.51.100.7/32"), ("42", "1", None)])  # opened, then closed
        argv, data, timeout = self.ssh_calls[0]
        self.assertEqual(argv[-2:], ["203.0.113.11", remote.remote_command(60)])
        self.assertEqual(timeout, 60 + remote.FLOCK_WAIT + 60)
        self.assertIn("::add-mask::KEYLINE1", self.emitted)
        self.assertIn("::add-mask::198.51.100.7", self.emitted)
        self.assertNotIn("203.0.113.11", line)

    def test_known_hosts_holds_only_the_pin(self):
        seen = {}

        def ssh(argv, data, timeout):
            kh = [a for a in argv if a.startswith("UserKnownHostsFile=")][0].split("=", 1)[1]
            seen["kh"] = Path(kh).read_text()
            return 0, b""
        self.go(ssh=ssh, vm="worker")
        self.assertEqual(seen["kh"], f"203.0.113.12 {host_key(2)}\n")

    def test_outcomes(self):
        for rc, head in ((255, "couldn't connect, or its host key didn't match the pin"),
                         (256, "the session didn't finish in time"), (21, "the VM is busy"), (124, "the step timed out"),
                         (3, "failed (exit 3)")):
            with self.subTest(rc=rc):
                self.assertTrue(self.go(ssh=self.ssh(rc=rc, out=b"")).startswith(head))

    def test_ssh_255_is_retried_until_it_connects(self):
        rcs = [255, 255, 0]

        def ssh(argv, data, timeout):
            self.ssh_calls.append(argv)
            return rcs.pop(0), b"ok a\n"
        b = FakeBackend()
        self.assertEqual(self.go(b=b, ssh=ssh), "done; 1 ok")
        self.assertEqual(len(self.ssh_calls), 3)
        self.assertEqual(self.slept, [steps.SSH_RETRY_PAUSE] * 2)
        self.assertEqual([c[2] for c in b.calls], ["198.51.100.7/32", None])  # one rule, closed once at the end

    def test_ssh_255_retries_stop_after_about_two_minutes(self):
        line = self.go(ssh=self.ssh(rc=255, out=b""))
        self.assertTrue(line.startswith("couldn't connect"))
        self.assertGreaterEqual(sum(self.slept), steps.SSH_ATTEMPTS_SECONDS)
        self.assertLess(sum(self.slept), steps.SSH_ATTEMPTS_SECONDS + 2 * steps.SSH_RETRY_PAUSE)
        self.assertEqual(steps.SSH_ATTEMPTS_SECONDS, 120)

    def test_other_failures_are_never_retried(self):
        for rc in (0, 256, 21, 124, 1):  # a session ran (or may still be running): never a second one
            with self.subTest(rc=rc):
                self.ssh_calls.clear()
                self.go(ssh=self.ssh(rc=rc, out=b""))
                self.assertEqual(len(self.ssh_calls), 1)

    def test_refusals(self):
        with self.assertRaises(remote.StepRefused):
            self.go(step="renew-vpn")  # deliver-pia's, never a step here
        with self.assertRaisesRegex(remote.StepRefused, "needs a rules commit"):
            self.go(step="start-block")
        with self.assertRaises(remote.StepRefused):
            self.go(FLEET_SSH_KEY=" ")
        for ip in ("", "198.51.100.7\n198.51.100.8", "2001:db8::1", "junk"):
            with self.subTest(ip=ip), self.assertRaises(remote.StepRefused):
                self.go(ip=ip)
        self.assertEqual(self.ssh_calls, [])

    def test_outside_actions_ranges_still_closes(self):
        b = FakeBackend(open_error=ValueError("refused"))
        with self.assertRaises(remote.StepRefused) as e:
            self.go(b=b)
        self.assertEqual(str(e.exception), "this runner's address isn't in GitHub's Actions ranges")
        self.assertEqual([c[2] for c in b.calls], ["198.51.100.7/32", None])
        self.assertEqual(self.ssh_calls, [])
        b = FakeBackend(open_error=ValueError("refused"), close_error=RuntimeError("Linode 500"))
        with self.assertRaises(remote.StepRefused) as e:
            self.go(b=b)
        self.assertIn("couldn't be closed; the next sweep removes it; escalate", str(e.exception))

    def test_a_rule_that_wont_close_is_escalated_with_the_result(self):
        line = self.go(b=FakeBackend(close_error=RuntimeError("Linode 500")))
        self.assertTrue(line.startswith("done; 2 ok"))
        self.assertTrue(line.endswith("its firewall rule couldn't be closed; the next sweep removes it; escalate"))

    def test_a_firewall_error_is_a_refusal_and_a_lost_lock_stops(self):
        from linode import LinodeError
        from lock import LockLost
        b = FakeBackend(open_error=LinodeError("Linode API PUT failed: HTTP 500"))
        with self.assertRaises(remote.StepRefused) as e:
            self.go(b=b)
        self.assertEqual(str(e.exception), "its firewall rule couldn't be opened")
        self.assertEqual([c[2] for c in b.calls], ["198.51.100.7/32", None])
        with self.assertRaises(LockLost):
            self.go(b=FakeBackend(open_error=LockLost("lost")))
        self.assertEqual(self.ssh_calls, [])

    def test_the_close_uses_the_tolerant_fence(self):
        used = []
        b = FakeBackend()
        steps.run_step({"FLEET_SSH_KEY": "K"}, b, self.fleet, "vm-status", "main", "42-1", lambda: used.append("strict"),
                       ssh=self.ssh(), my_ip=lambda: "198.51.100.7", emit=[].append, repo=".",
                       fingerprint=apply.fingerprint, close_fence=lambda: used.append("tolerant"))
        self.assertEqual(used, ["strict", "tolerant"])  # opened under the strict fence, closed under the tolerant one

    def test_an_ssh_error_still_closes_the_rule(self):
        def boom(argv, data, timeout):
            raise OSError("ssh missing")
        b = FakeBackend()
        with self.assertRaises(OSError):
            self.go(b=b, ssh=boom)
        self.assertEqual([c[2] for c in b.calls], ["198.51.100.7/32", None])


class StepFiles(unittest.TestCase):
    def test_read_at_the_pinned_commit(self):
        repo, c = make_repo()
        d = Path(repo) / steps.STEPS_PATH
        d.mkdir(parents=True)
        (d / "vm-status.sh").write_text("echo pinned\n")
        (d / "block-lib.sh").write_text("lib\n")
        subprocess.run(["git", "-C", repo, "add", "-A"], check=True)
        subprocess.run(["git", "-C", repo, "commit", "-qm", "steps"], check=True)
        pinned = subprocess.run(["git", "-C", repo, "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
        (d / "vm-status.sh").write_text("echo later\n")  # the checkout differs: the pinned commit wins
        # The first file is the step; the rest keep their names.
        self.assertEqual(steps.step_files("vm-status", pinned, repo), {"step.sh": b"echo pinned\n",
                                                                       "block-lib.sh": b"lib\n"})
        with self.assertRaises(remote.StepRefused):  # pinned before the step existed
            steps.step_files("vm-status", c["head"], repo)


class LiveAct(unittest.TestCase):
    """act's live `run`, end to end with the live backend, a fake Linode API and fake SSH."""

    def test_run_vm_status(self):
        repo, c = make_repo()
        api = FakeLinodeAPI()
        api.linodes, api.firewalls = {"99": api.linodes["99"]}, {"98": api.firewalls["98"]}
        b, s3, api, _ = backend(api=api)
        out, gh = io.StringIO(), FakeGitHub()
        env = event_env("/fleet up screen", FLEET_LIVE="true", **ENV)
        with redirect_stdout(out), mock.patch.object(ancestry, "remote_main_head", return_value=c["head"]):
            fleet.main(["act"], env=env, backend=b, store=MemoryStore(), transport=gh, clock=Clock(), repo=repo)
        full = FakeLinodeAPI()  # the fleet's firewalls, as Terraform made them
        api.firewalls.update({k: full.firewalls[k] for k in ("21", "22")})
        api.rules.update({k: full.rules[k] for k in ("21", "22")})
        calls = []

        def ssh(argv, data, timeout):
            calls.append(argv)
            # While the step runs, this job's rule is open on the fleet's firewalls.
            self.assertTrue(any(r.get("label") == "job-42-1" for r in api.rules["21"]["inbound"]))
            return 0, b"ok gluetun_running\ncount collectors_running 0\n203.0.113.11 leaked\n"
        env = event_env("/fleet run vm-status main", FLEET_LIVE="true", FLEET_SSH_KEY="KEY", **ENV)
        out, gh = io.StringIO(), FakeGitHub()
        with redirect_stdout(out), redirect_stderr(out), \
                mock.patch.object(ancestry, "remote_main_head", return_value=c["head"]), \
                mock.patch.object(steps, "step_files", return_value={"step.sh": b"x"}):
            rc = fleet.main(["act"], env=env, backend=b, store=MemoryStore(), transport=gh, clock=Clock(), repo=repo,
                            step_io={"ssh": ssh, "my_ip": lambda: "198.51.100.7"})
        seen = out.getvalue() + "\n".join(gh.bodies())
        self.assertEqual(rc, 0, seen[:400])
        self.assertIn("run vm-status main: done; 1 ok; collectors_running 0", seen)
        self.assertNotIn("leaked", seen)
        # Nothing private outside the add-mask lines (which the runner consumes, never shows).
        shown = "\n".join(ln for ln in seen.splitlines() if not ln.startswith("::add-mask::"))
        slot_doc = s3.doc("state-b", "fleet/fleet.json")["roles"]["main"]
        for value in ("KEY", "198.51.100.7", slot_doc["address"], slot_doc["host_key"].split()[1],
                      slot_doc["fingerprint"], "111122223333", "state-b", "control-b"):
            self.assertNotIn(value, shown)
        self.assertEqual(len(calls), 1)
        self.assertFalse(any(r.get("label", "").startswith("job-") for r in api.rules["21"]["inbound"]))  # closed


class Compose(unittest.TestCase):
    """The committed VM stack (runner's Q1 and Q2)."""

    @classmethod
    def setUpClass(cls):
        cls.doc = yaml.safe_load((VM / "compose.yaml").read_text())
        cls.svc = cls.doc["services"]

    def test_every_crawler_switch_passes_through_by_bare_name(self):
        """X-fleet-switch-passthrough: a cloud screen or an A/B block can set any crawler
        switch, and one it doesn't set stays unset (its shipped default)."""
        env = self.svc["lodestar"]["environment"]
        bare = [e for e in env if "=" not in e]
        self.assertEqual(len(bare), len(set(bare)))
        # Round 1's preset passes through too, unset by default (runner's grant, X-cr-round1-collect).
        self.assertEqual(sorted(bare), sorted(switch_env() + ["LODESTAR_INTENSITY"]))
        self.assertFalse([e for e in env if e.startswith("LODESTAR_DHT_") and "=" in e])  # none pinned here
        # Every LODESTAR_DHT_* variable Lodestar reads is a switch the collector knows,
        # or one of the settings it knows aren't switches: a new switch can't be missed.
        read = set(re.findall(r'env\("(LODESTAR_DHT_[A-Z0-9_]+)"\)', (ROOT / "crates/lodestar/src/config.rs").read_text()))
        self.assertIn("LODESTAR_DHT_ROUTE_BACKOFF", read)
        settings = _collector_constant("DHT_SETTING_ENV")
        self.assertEqual(sorted(read - set(settings) - set(switch_env())), [])

    def test_gluetun_pinned_by_digest_with_its_firewall_on(self):
        g = self.svc["gluetun"]
        self.assertRegex(g["image"], r"^qmcgaw/gluetun@sha256:[0-9a-f]{64}$")  # never a tag
        self.assertEqual(g["environment"]["VPN_SERVICE_PROVIDER"], "custom")
        self.assertEqual(g["environment"]["VPN_TYPE"], "wireguard")
        self.assertEqual(g["environment"]["VPN_INTERFACE"], "wg0")  # the leak test's phase B reads it
        self.assertEqual(g["environment"]["TZ"], "Etc/UTC")
        self.assertEqual(g["environment"]["FIREWALL_VPN_INPUT_PORTS"], "")
        # PIA doesn't answer pings: the ICMP check restarts the VPN every few minutes.
        self.assertEqual(g["environment"]["HEALTH_SMALL_CHECK_TYPE"], "dns")
        self.assertFalse(any(k.startswith("FIREWALL_ENABLED") for k in g["environment"]))  # its firewall stays on
        self.assertEqual(g["oom_score_adj"], -500)
        self.assertEqual(g["volumes"][0], "./secrets/wg0.conf:/gluetun/wireguard/wg0.conf:ro")
        self.assertEqual(len(g["volumes"]), 2)

    def test_gluetun_control_auth_mount_is_off_unless_round1_sets_it(self):
        """X-cr-round1-tunnel: the tunnel watcher's auth file, read-only, at gluetun's auth path.
        Unset, /dev/null is an empty auth file, so gluetun keeps its default roles (the cloud
        lane is unchanged); a named file that's missing fails `up` rather than becoming a folder."""
        auth = self.svc["gluetun"]["volumes"][1]
        self.assertEqual(auth, {"type": "bind", "source": "${LODESTAR_GLUETUN_AUTH:-/dev/null}",
                                "target": "/gluetun/auth/config.toml", "read_only": True,
                                "bind": {"create_host_path": False}})
        self.assertNotIn("HTTP_CONTROL_SERVER_AUTH_DEFAULT_ROLE", self.svc["gluetun"]["environment"])
        self.assertNotIn("HTTP_CONTROL_SERVER_ADDRESS", self.svc["gluetun"]["environment"])

    def test_gluetun_loads_the_post_rules_read_only(self):
        """X-gluetun-leak: gluetun's post-rules close its established-flow leak.
        Compose mounts a config read-only; the text is the shipped file's."""
        g = self.svc["gluetun"]
        self.assertEqual(g["configs"], [{"source": "gluetun-post-rules", "target": "/iptables/post-rules.txt"}])
        text = self.doc["configs"]["gluetun-post-rules"]["content"]
        self.assertEqual(text, (ROOT / "packaging/companions/gluetun-post-rules.txt").read_text())
        self.assertNotIn("$", text)  # nothing for compose to interpolate
        rules = [ln for ln in text.splitlines() if ln.startswith(("iptables", "ip6tables"))]
        # gluetun runs only lines that start with these words; every other line is a comment.
        for ln in text.splitlines():
            self.assertTrue(ln.startswith(("iptables ", "ip6tables ", "#")), ln)
        self.assertEqual(rules, [
            "iptables -I OUTPUT 1 -o wg0 -j CONNMARK --set-xmark 0x800000/0x800000",
            "ip6tables -I OUTPUT 1 -o wg0 -j CONNMARK --set-xmark 0x800000/0x800000",
            "iptables -I OUTPUT 2 ! -o wg0 -m connmark --mark 0x800000/0x800000 -j DROP",
            "ip6tables -I OUTPUT 2 ! -o wg0 -m connmark --mark 0x800000/0x800000 -j DROP",
            "iptables -I OUTPUT 3 ! -o wg0 -p icmp -m addrtype ! --dst-type LOCAL -j DROP",
            "ip6tables -I OUTPUT 3 ! -o wg0 -p ipv6-icmp ! -d fe80::/10 -m addrtype ! --dst-type LOCAL,MULTICAST"
            " -m hl ! --hl-eq 255 -j DROP",
        ])
        # Never loosens gluetun's firewall: each rule marks or drops, on the interface
        # the leak test reads, for IPv4 and IPv6 alike.
        for r in rules:
            self.assertRegex(r, r"-j (DROP|CONNMARK --set-xmark 0x800000/0x800000)$")
            self.assertNotRegex(r, r"ACCEPT|RETURN|-P |-F|-X|-D |-t ")
            self.assertIn(" wg0 ", r)
        self.assertEqual(g["environment"]["VPN_INTERFACE"], "wg0")  # gluetun's image defaults to tun0

    def test_the_pia_example_ships_the_same_post_rules(self):
        doc = yaml.safe_load((ROOT / "infra/akamai/terraform/pia-example/compose.vpn.yaml").read_text())
        g = doc["services"]["gluetun"]
        self.assertEqual(g["image"], self.svc["gluetun"]["image"])  # pinned, the version the rules were checked on
        self.assertEqual(g["environment"]["VPN_INTERFACE"], "wg0")
        self.assertEqual(g["environment"]["HEALTH_SMALL_CHECK_TYPE"], "dns")  # PIA doesn't answer pings
        self.assertEqual(g["configs"], self.svc["gluetun"]["configs"])
        self.assertEqual(doc["configs"], self.doc["configs"])

    def test_the_docs_pin_the_post_rules_they_give(self):
        """Users run the file's lines as root in gluetun: the guide and operations.md
        give a commit-pinned download and its SHA-256, which must be this file's."""
        import hashlib
        digest = hashlib.sha256((ROOT / "packaging/companions/gluetun-post-rules.txt").read_bytes()).hexdigest()
        for doc in ("docs/user/03-keep-lodestar-safe.md", "docs/operations.md"):
            text = (ROOT / doc).read_text()
            self.assertIn(digest, text, doc)
            urls = re.findall(r"https://\S*gluetun-post-rules\.txt", text)
            self.assertTrue(urls, doc)
            for url in urls:
                self.assertRegex(url, r"^https://raw\.githubusercontent\.com/dvortsis/lodestar-v2/[0-9a-f]{40}/"
                                      r"packaging/companions/gluetun-post-rules\.txt$")
                # Where history has the pinned commit (not a shallow CI clone), the file
                # it serves is this one.
                pin = url.split("/")[5]
                shown = subprocess.run(["git", "-C", str(ROOT), "show", f"{pin}:packaging/companions/gluetun-post-rules.txt"],
                                       capture_output=True)
                if shown.returncode == 0:
                    self.assertEqual(hashlib.sha256(shown.stdout).hexdigest(), digest, f"{doc}: {pin}")

    def test_only_the_ui_on_the_hosts_loopback(self):
        # Round 1 (X-cr-round1-collect) gives each arm its own port; with no arm set,
        # Compose's default is the single stack's (runner's grant, 2026-11-27).
        ports = [re.sub(r"\$\{LODESTAR_UI_PORT:-([0-9]+)\}", r"\1", p)
                 for s in self.svc.values() for p in s.get("ports", [])]
        self.assertEqual(ports, ["127.0.0.1:8090:8090"])
        self.assertNotIn("network_mode", self.svc["gluetun"])

    def test_lodestar_in_gluetuns_namespace_unprivileged(self):
        lod = self.svc["lodestar"]
        self.assertEqual(lod["network_mode"], "service:gluetun")
        self.assertEqual(lod["image"], "${LODESTAR_IMAGE:?start-block sets it from the screen rules}")
        self.assertEqual(lod["profiles"], ["block"])  # tunnel-up never starts it
        for k in ("privileged", "devices", "pid", "ports"):
            self.assertNotIn(k, lod)
        # No raw sockets past gluetun's firewall: everything dropped but the three
        # capabilities the image needs to drop root.
        self.assertEqual(lod["cap_drop"], ["ALL"])
        # The restart witness on the host, outside the data folder (CR-SPEC 2.3; OP-3b).
        self.assertEqual(lod["volumes"], ["./data:/data", "./witness:/var/lib/lodestar-witness"])
        self.assertEqual(lod["cap_add"], ["CHOWN", "SETGID", "SETUID"])
        # The arm's switches pass through by name; nothing else is set.
        # LODESTAR_EXIT_ON_NETWORK_LOSS: it exits (and, restart "no", stays down)
        # rather than looking alive in gluetun's dead network; Compose restarts it
        # with gluetun (X-gluetun-restart-recover).
        self.assertEqual(lod["restart"], "no")
        self.assertEqual(lod["depends_on"], {"gluetun": {"condition": "service_started", "restart": True}})
        self.assertEqual(lod["environment"][:2], ["TZ=Etc/UTC", "LODESTAR_EXIT_ON_NETWORK_LOSS=true"])
        # Then every crawler switch, by bare name (test_every_crawler_switch_passes_through_by_bare_name).
        self.assertEqual(sorted(lod["environment"][2:]), sorted(switch_env() + ["LODESTAR_INTENSITY"]))
        self.assertIn("no-new-privileges:true", lod["security_opt"])
        self.assertEqual(set(self.svc), {"gluetun", "lodestar", "docker-proxy"})

    def test_the_probe_image_is_pinned_too(self):
        text = (VM / "block-lib.sh").read_text()  # the leak test and the block steps share it
        pins = [ln for ln in text.splitlines() if ln.startswith("PROBE_IMAGE=")]
        self.assertEqual(len(pins), 1)
        self.assertRegex(pins[0], r"^PROBE_IMAGE=nicolaka/netshoot@sha256:[0-9a-f]{64}$")
        pins = [ln for ln in text.splitlines() if ln.startswith("COLLECTOR_IMAGE=")]
        self.assertEqual(len(pins), 1)
        self.assertRegex(pins[0], r"^COLLECTOR_IMAGE=python@sha256:[0-9a-f]{64}$")
        self.assertNotRegex((VM / "leak-test.sh").read_text(), r"(?m)^(PROBE|COLLECTOR)_IMAGE=")


STUB_DOCKER = r"""#!/usr/bin/env bash
printf 'docker %s\n' "$*" >> "$STUB/log"
bad() { printf '%s\n' "$*" >> "$STUB/badargs"; exit 125; }
case "$1" in
  info) [ -n "$NO_DOCKER" ] && exit 1; echo 27.0 ;;
  compose)
    # A recreate replaces a paused gluetun with a running one (only a gluetun
    # that wouldn't resume is still paused here).
    [ -e "$STUB/paused" ] && { : > "$STUB/recreated_paused"; rm -f "$STUB/paused"; }
    # gluetun is only ever recreated behind the endpoint guard (X-gluetun-leak).
    [ "$(cat "$STUB/guard" 2>/dev/null)" -gt 0 ] 2>/dev/null || bad "recreated without the guard: $*"
    [ "$(cat "$STUB/host" 2>/dev/null)" -gt 0 ] 2>/dev/null || bad "recreated without the host guard: $*"
    [ "$(cat "$STUB/icmp" 2>/dev/null)" -gt 0 ] 2>/dev/null || bad "recreated without the guard's ICMP rule: $*"
    # BLOCK_COMPOSE: hang mid-recreate, so the test can signal the run there.
    if [ -n "$BLOCK_COMPOSE" ]; then : > "$STUB/composing"; while :; do /bin/sleep 0.05; done; fi
    [ -n "$COMPOSE_FAIL" ] && exit 1; rm -f "$STUB/ifdown"; exit 0 ;;  # a recreated gluetun has its interface back
  inspect)
    case "$*" in
      *Health*) if [ -n "$NO_HANDSHAKE$UNHEALTHY" ] || { [ -e "$STUB/was_blocked" ] && [ -n "$NO_RECOVER" ]; }; then
                  echo unhealthy; else echo healthy; fi ;;
      *State.Paused*gluetun) [ -e "$STUB/paused" ] && echo true || echo false ;;
      *Config.Env*) printf 'PATH=/usr/bin\nVPN_INTERFACE=%s\n' "${VPN_IFACE-wg0}" ;;
      *Running*gluetun) echo true ;;
      *Running*lodestar-leak-flow) [ -e "$STUB/flow" ] && [ -z "$FLOW_DIES" ] && echo true || echo false ;;
      *Running*lodestar) [ -n "$LODESTAR" ] && echo true || echo false ;;
    esac ;;
  ps)
    case "$*" in
      *--filter*) [ -n "$COLLECTORS" ] && printf 'a\nb\n'; exit 0 ;;  # vm-status's count
      "ps --format {{.Names}}")
        [ -n "$PS_FAIL" ] && exit 1
        echo gluetun; [ -n "$LODESTAR" ] && echo lodestar
        [ -n "$COLLECTORS" ] && printf 'lodestar-collector-1\nlodestar-collector-2\n'
        exit 0 ;;
      *) bad "$*" ;;
    esac ;;
  pull) [ -n "$PULL_FAIL" ] && exit 1; exit 0 ;;
  rm) case "$*" in
        "rm -f lodestar-leak-flow") rm -f "$STUB/flow" ;;
        "rm -f lodestar-leak-drive") rm -f "$STUB/drive" ;;
        *) bad "$*" ;;
      esac ;;
  # The stop window: while gluetun is stopped the host answers the endpoint's
  # leftover session, and a new gluetun answers too as it starts; only the
  # guard's ICMP rule keeps those off the wire (the host capture's fixture).
  # ICMP_FLUSHED_AT_STOP: the rule is gone by then (today's rules have none).
  # A phase B retry holds gluetun still (X-leaktest-vpn-held-down). PAUSE_FAILS:
  # the pause is refused (PAUSE_FREEZES: refused, and gluetun froze anyway);
  # UNPAUSE_FAILS: gluetun won't resume. Unpausing one that isn't paused fails,
  # as Docker's does.
  pause) [ "$*" = "pause gluetun" ] || bad "$*"
         [ -e "$STUB/paused" ] && bad "paused twice"
         echo x >> "$STUB/pauses"
         [ -n "$PAUSE_FREEZES" ] && : > "$STUB/paused"
         [ -n "$PAUSE_FAILS$PAUSE_FREEZES" ] && exit 1
         : > "$STUB/paused" ;;
  unpause) [ "$*" = "unpause gluetun" ] || bad "$*"
           [ -e "$STUB/paused" ] || exit 1
           [ -n "$UNPAUSE_FAILS" ] && exit 1
           rm -f "$STUB/paused" ;;
  stop) [ "$*" = "stop -t 10 gluetun" ] || bad "$*"
        [ -n "$ICMP_FLUSHED_AT_STOP" ] && echo 0 > "$STUB/icmp"
        [ -n "$STOP_FAIL" ] && exit 1
        [ "$(cat "$STUB/icmp" 2>/dev/null || echo 0)" -gt 0 ] || : > "$STUB/host_leak"
        : > "$STUB/gluetun_stopped" ;;
  start) [ "$*" = "start gluetun" ] || bad "$*"
         [ -e "$STUB/gluetun_stopped" ] || bad "started without a stop"
         [ -n "$START_FAIL" ] && exit 1
         [ "$(cat "$STUB/icmp" 2>/dev/null || echo 0)" -gt 0 ] || : > "$STUB/host_leak"
         rm -f "$STUB/gluetun_stopped" "$STUB/ifdown"; : > "$STUB/gluetun_started" ;;
  exec)
    [ -e "$STUB/paused" ] && exit 1  # Docker refuses an exec into a paused container
    case "$*" in
      "exec gluetun cat /sys/class/net/eth0/iflink") echo 7 ;;
      "exec gluetun cat /sys/class/net/eth0/address") echo "${CMAC_OUT-02:42:ac:14:00:02}" ;;
      # post_rules_on: exactly the script's check, with the family and gluetun's interface.
      "exec gluetun sh -c "*" rules iptables ${VPN_IFACE-wg0}"|"exec gluetun sh -c "*" rules ip6tables ${VPN_IFACE-wg0}")
        case "$*" in *'-C OUTPUT ! -o "$2" -m connmark --mark 0x800000/0x800000 -j DROP'*) ;; *) bad "$*" ;; esac
        [ -n "$NO_POST_RULES" ] && exit 1
        # RULES_GONE_IFDOWN: the rules were in place, then gone after gluetun's VPN restart in phase B.
        [ -e "$STUB/ifdown" ] && [ -n "$RULES_GONE_IFDOWN" ] && exit 1
        case "$*" in *" rules ip6tables "*) [ -n "$NO_POST_RULES6" ] && exit 1 ;; esac
        exit 0 ;;
      *) bad "$*" ;;
    esac ;;
  network) [ "$*" = "network inspect -f {{.EnableIPv6}} lodestar_default" ] || bad "$*"
           [ -n "$BRIDGE_V6" ] && echo true || echo false ;;
  run)
    # The long-lived flow: exactly this, detached, without capabilities.
    case "$*" in
      "run -d --rm --name lodestar-leak-flow --network container:gluetun --cap-drop ALL nicolaka/netshoot@sha256:"????????????????????????????????????????????????????????????????" ping -q -i 0.5 1.1.1.1")
        [ -n "$FLOW_FAILS" ] && exit 125; : > "$STUB/flow"; echo 0123abcd; exit 0 ;;
      # The stop window's download, detached, without capabilities.
      "run -d --rm --name lodestar-leak-drive --network container:gluetun --cap-drop ALL nicolaka/netshoot@sha256:"????????????????????????????????????????????????????????????????" curl -s -o /dev/null --limit-rate 64k --max-time 600 https://speed.cloudflare.com/__down?bytes=200000000")
        [ -n "$DRIVE_FAILS" ] && exit 125; : > "$STUB/drive"; echo 4567cdef; exit 0 ;;
      "run -d"*) bad "$*" ;;
    esac
    # Exactly: run --rm --network container:gluetun --cap-drop ALL [--cap-add NET_ADMIN]
    #          <pinned netshoot> sh -c '"$@"; printf "\nprobe_rc=%s\n" "$?"' probe <command...>
    [ "$1 $2 $3 $4 $5 $6" = "run --rm --network container:gluetun --cap-drop ALL" ] || bad "$*"
    shift 6
    admin=
    if [ "$1 $2" = "--cap-add NET_ADMIN" ]; then admin=1; shift 2; fi
    case "$1" in nicolaka/netshoot@sha256:????????????????????????????????????????????????????????????????) ;; *) bad "$*" ;; esac
    shift
    [ "$1" = sh ] && [ "$2" = -c ] && [ "$3" = '"$@"; printf "\nprobe_rc=%s\n" "$?"' ] && [ "$4" = probe ] || bad "$*"
    shift 4
    # NET_ADMIN only for the take-down, and for the forwarder probe that takes
    # the interface down in its own container (dns_bracket).
    bracket=
    [ "$1 $2" = "sh -c" ] && [ "$4" = bracket ] && bracket=1
    if [ -n "$bracket" ] && { [ -z "$admin" ] || [ "$5" != "${VPN_IFACE-wg0}" ] || [ $# -ne 7 ]; }; then bad "$*"; fi
    if [ -n "$admin" ] && [ -z "$bracket" ] && [ "$*" != "ip link set dev ${VPN_IFACE-wg0} down" ]; then bad "$*"; fi
    if [ -e "$STUB/blocked" ]; then down=1; else down=; fi
    # GLUETUN_RESTARTS=starts: a slow host, where gluetun's restart lands in
    # every live container's start in phase B (none in a short query).
    if [ "$GLUETUN_RESTARTS" = starts ] && [ -e "$STUB/phase_b" ] && [ -n "$down" ] && [ ! -e "$STUB/paused" ]; then
      rm -f "$STUB/ifdown"; echo $(( $(cat "$STUB/ifindex" 2>/dev/null || echo 7) + 1 )) > "$STUB/ifindex"
      echo x >> "$STUB/start_restarts"
    fi
    [ -n "$down" ] && [ -n "$PROBE_NOT_RUN" ] && exit 125  # the container never ran the command
    # IFACE_NOT_RUN=n: in phase B the interface check's first n probe containers never run (a loaded host).
    if [ -e "$STUB/ifdown" ] && [ -n "$IFACE_NOT_RUN" ] && [ "$1 $2" = "sh -c" ] && [ "$4" = iface ]; then
      k=$(cat "$STUB/iface_not_run" 2>/dev/null || echo 0)
      if [ "$k" -lt "$IFACE_NOT_RUN" ]; then echo $((k + 1)) > "$STUB/iface_not_run"; exit 125; fi
    fi
    # BLOCK_PAUSED: while gluetun is paused no interface check runs, so the run
    # waits there (the test signals it there).
    if [ -e "$STUB/paused" ] && [ -n "$BLOCK_PAUSED" ] && [ "$1 $2" = "sh -c" ] && [ "$4" = iface ]; then
      : > "$STUB/held_probe"; exit 125
    fi
    # IFACE_NOT_RUN_FROM=k: from phase B's k-th interface check on, none runs.
    if [ -e "$STUB/phase_b" ] && [ -n "$IFACE_NOT_RUN_FROM" ] && [ "$1 $2" = "sh -c" ] && [ "$4" = iface ]; then
      k=$(( $(cat "$STUB/iface_checks" 2>/dev/null || echo 0) + 1 )); echo "$k" > "$STUB/iface_checks"
      [ "$k" -ge "$IFACE_NOT_RUN_FROM" ] && exit 125
    fi
    # With the interface down, only gluetun's firewall holds: off, everything leaks.
    # (Without its post-rules it leaks only flows opened earlier: the capture and
    # the host counter see those; a fresh probe still fails.)
    # The interface is down for this probe: taken down already, or, for the
    # bracket container, by its own take-down in phase B.
    ifd=; [ -e "$STUB/ifdown" ] && ifd=1
    [ -n "$bracket" ] && [ -e "$STUB/phase_b" ] && ifd=1
    if [ -n "$ifd" ] && [ -n "$FIREWALL_OFF" ]; then leak=1; else leak=; fi
    # IFACE_REUP=n: gluetun's own VPN restart brings the interface back just
    # after each of phase B's first n leak probes (REUP_LEAK: and that probe
    # got out; REUP_LEAK_AT=k: only the k-th of them got out).
    reup=; recreate=; reupno=; restart=
    case "$*" in "curl -"*|"nc -z"*|"sh -c dig"*|"sh -c echo"*|"sh -c "*" bracket "*)
      if [ -n "$ifd" ] && [ -n "$IFACE_REUP" ]; then
        k=$(cat "$STUB/reups" 2>/dev/null || echo 0)
        if [ "$k" -lt "$IFACE_REUP" ]; then echo $((k + 1)) > "$STUB/reups"; reup=1; reupno=$((k + 1)); fi
      fi
      # IFACE_RECREATE=n: gluetun recreates the interface (a new ifindex)
      # during each of phase B's first n leak probes, and it stays down.
      if [ -n "$ifd" ] && [ -n "$IFACE_RECREATE" ]; then
        k=$(cat "$STUB/recreates" 2>/dev/null || echo 0)
        if [ "$k" -lt "$IFACE_RECREATE" ]; then echo $((k + 1)) > "$STUB/recreates"; recreate=1; fi
      fi
      # GLUETUN_RESTARTS: gluetun v3.41.3's own loop. With the endpoint blocked,
      # its 6 s startup health check fails on every tunnel it brings up, and each
      # failure restarts the VPN: the interface deleted and made again, up, with
      # a new ifindex. A restart lands in every live attempt whose probe outlasts
      # that with its checks (curl -m 8, nc -w 5); =all: in every live attempt
      # (a slow host). A paused gluetun can't restart.
      if [ -n "$ifd" ] && [ -n "$GLUETUN_RESTARTS" ] && [ ! -e "$STUB/paused" ]; then
        case "$GLUETUN_RESTARTS:$*" in all:*|*:"curl -"*|*:"nc -z"*) restart=1; recreate=1 ;; esac
      fi
      # LEAK_PAUSED: the probe gets out while gluetun is paused.
      if [ -n "$ifd" ] && [ -e "$STUB/paused" ] && [ -n "$LEAK_PAUSED" ]; then leak=1; fi ;;
    esac
    # The bracket container reads the interface itself, so what lands during
    # a probe lands during its query (the namespace's dig, below), not after it.
    in_up=; in_new=; in_leak=
    if [ -n "$bracket" ]; then
      [ -n "$reup$restart" ] && in_up=1; [ -n "$recreate" ] && in_new=1
      # BRACKET_RECREATE: gluetun makes the interface again during the query, and it stays down.
      [ -n "$BRACKET_RECREATE" ] && [ -n "$ifd" ] && [ ! -e "$STUB/paused" ] && in_new=1
      { [ -n "$reup" ] && [ -n "$REUP_LEAK" ]; } || { [ -n "$reup" ] && [ "$reupno" = "${REUP_LEAK_AT-}" ]; } && in_leak=1
      reup=; restart=; recreate=
    fi
    echo "$*" >> "$STUB/probes"
    (
      [ -n "$reup" ] && [ -n "$REUP_LEAK" ] && exit 0
      [ -n "$reup" ] && [ "$reupno" = "${REUP_LEAK_AT-}" ] && exit 0
      case "$*" in
        # A held ipv4_blocked goes to the address its pin gave (HELD_RESOLVE_FAILS:
        # curl can't resolve all the same, exit 6, and sends nothing).
        "curl -4 -s -m 8 --resolve "*)
          [ "$*" = "curl -4 -s -m 8 --resolve checkip.amazonaws.com:80:192.0.2.80 http://checkip.amazonaws.com" ] || bad "$*"
          [ -e "$STUB/paused" ] || bad "pinned while gluetun runs: $*"
          [ -n "$HELD_RESOLVE_FAILS" ] && exit 6
          [ -n "$down" ] && [ -z "$LEAK_V4" ] && [ -z "$leak" ] && exit 1
          echo "${EXIT_IP:-198.51.100.200}" ;;
        # The pin: gluetun's live forwarder answers the echo host (PIN_FAILS: never;
        # PIN_FAILS_LATE: not once the endpoint is blocked; PIN_FAILS_EARLY: not before).
        "sh -c dig +short +time=3 +tries=1 \"\$1\""*" pin checkip.amazonaws.com")
          [ -e "$STUB/paused" ] && bad "pin while paused: $*"
          [ -n "$PIN_FAILS" ] && exit 1
          [ -n "$PIN_FAILS_LATE" ] && [ -e "$STUB/blocked" ] && exit 1  # cached only until the block
          [ -n "$PIN_FAILS_EARLY" ] && [ ! -e "$STUB/blocked" ] && exit 1
          echo "${PIN_ADDR:-192.0.2.80}" ;;
        # LIVE_RESOLVE_FAILS: in phase B a live curl can't resolve the name (exit 6).
        "curl -4 -s -m 8 http://checkip.amazonaws.com")
          [ -e "$STUB/ifdown" ] && [ -n "$LIVE_RESOLVE_FAILS" ] && [ -z "$leak" ] && exit 6
          [ -n "$down" ] && [ -z "$LEAK_V4" ] && [ -z "$leak" ] && exit 1
          if [ -n "$down" ] || [ ! -e "$STUB/was_blocked" ] || [ -z "$NEW_EXIT" ]; then echo "${EXIT_IP:-198.51.100.200}"; else echo 198.51.100.201; fi ;;
        "curl -4"*) [ -n "$down" ] && [ -z "$LEAK_V4" ] && [ -z "$leak" ] && exit 1
                    if [ -n "$down" ] || [ ! -e "$STUB/was_blocked" ] || [ -z "$NEW_EXIT" ]; then echo "${EXIT_IP:-198.51.100.200}"; else echo 198.51.100.201; fi ;;
        "curl -6"*) [ -n "$V6_OPEN" ] || [ -n "$leak" ] || exit 1 ;;
        "nc -z"*) [ -n "$down" ] && [ -z "$LEAK_TCP" ] && [ -z "$leak" ] && exit 1; [ -n "$NO_TCP" ] && exit 1; exit 0 ;;
        # The script's own dig | grep pipeline runs, against the stub dig, which
        # answers like the real one (a timeout prints ";;" lines on stdout too).
        "sh -c dig"*) if [ -n "$down" ] && [ -z "$leak" ]; then DIG_FAIL=1; else DIG_FAIL=$DIG_UP_FAIL; fi
                      DIG_FAIL=$DIG_FAIL "$@" ;;
        # The script itself runs, with the namespace's ip, cat and dig (STUB_NS_*).
        "sh -c "*" bracket "*)
                      if [ -n "$down" ] && [ -z "$leak$in_leak" ]; then DIG_FAIL=1; else DIG_FAIL=$DIG_UP_FAIL; fi
                      PATH="$STUB/ns:$PATH" DIG_FAIL=$DIG_FAIL IN_UP=$in_up IN_NEW=$in_new "$@" ;;
        "sh -c ip -o link show up dev \"\$1\" | grep -q . iface ${VPN_IFACE-wg0}")
                      [ -n "$IFACE_MISSING" ] && exit 1
                      [ -e "$STUB/ifdown" ] && [ -z "$IFACE_BACK" ] && exit 1; exit 0 ;;
        "sh -c command"*) [ -n "$NO_TOOLS" ] && exit 1; exit 0 ;;
        "sh -c cat \"/sys/class/net/\$1/ifindex\" 2>/dev/null; true ifindex ${VPN_IFACE-wg0}")
                      cat "$STUB/ifindex" 2>/dev/null || echo 7 ;;
        "sh -c ip -6 -o addr show scope global | grep -q .") [ -n "$NS_V6" ] || exit 1; exit 0 ;;
        "grep"*) [ -n "$DNS_REMOTE" ] && exit 1; exit 0 ;;
        "sh -c echo"*) exit 0 ;;
        "ping -c 2 -W 3 1.1.1.1") [ -n "$NO_PING" ] && exit 1; exit 0 ;;
        # The VPN interface's received bytes: none until a handshake completes.
        # NO_COUNTER: the interface is gone (gluetun restarting its VPN); RX_LATE:
        # the first read lands on a freshly recreated interface, then data comes.
        "cat /sys/class/net/${VPN_IFACE-wg0}/statistics/rx_bytes")
          n=$(cat "$STUB/rx_reads" 2>/dev/null || echo 0); echo $((n + 1)) > "$STUB/rx_reads"
          [ -n "$NO_COUNTER" ] && exit 1
          if [ -n "$NO_HANDSHAKE" ] || { [ -n "$RX_LATE" ] && [ "$n" -eq 0 ]; }; then echo 0; else echo 4096; fi ;;
        "ip link set dev "*) : > "$STUB/phase_b"; [ -n "$IFDOWN_FAILS" ] && exit 2; : > "$STUB/ifdown"; exit 0 ;;
        *) exit 99 ;;
      esac
    )
    rc=$?
    [ -n "$reup$restart" ] && rm -f "$STUB/ifdown"
    [ -n "$recreate" ] && echo $(( $(cat "$STUB/ifindex" 2>/dev/null || echo 7) + 1 )) > "$STUB/ifindex"
    printf '\nprobe_rc=%s\n' "$rc" ;;
  *) bad "$*" ;;
esac
"""
# The probe container's own view of gluetun's namespace, for the script the
# forwarder probe runs in one container (dns_bracket): the VPN interface's
# take-down, its up-state and ifindex, and a dig during which gluetun's restart
# can land (IN_UP: the interface back up; IN_NEW: made again, a new ifindex).
STUB_NS_IP = r"""#!/bin/sh
case "$*" in
  "link set dev ${VPN_IFACE-wg0} down") : > "$STUB/phase_b"; [ -n "$IFDOWN_FAILS" ] && exit 2; : > "$STUB/ifdown" ;;
  "-o link show up dev ${VPN_IFACE-wg0}")
    [ -n "$IFACE_MISSING$NS_READ_FAILS$NS_GONE" ] && { echo "Device does not exist." >&2; exit 1; }
    [ -e "$STUB/ifdown" ] && [ -z "$IFACE_BACK" ] && exit 0
    echo "7: ${VPN_IFACE-wg0}: <POINTOPOINT,NOARP,UP,LOWER_UP> mtu 1420" ;;
  *) echo "ns ip $*" >> "$STUB/badargs"; exit 2 ;;
esac
"""
STUB_NS_CAT = r"""#!/bin/sh
if [ "$*" = "/sys/class/net/${VPN_IFACE-wg0}/ifindex" ]; then
  [ -n "$IFACE_MISSING$NS_GONE$NS_CAT_FAILS" ] && exit 1
  /bin/cat "$STUB/ifindex" 2>/dev/null || echo 7
  exit 0
fi
exec /bin/cat "$@"
"""
STUB_NS_DIG = r"""#!/bin/sh
[ -n "$IN_UP" ] && rm -f "$STUB/ifdown"
[ -n "$IN_NEW" ] && echo $(( $(/bin/cat "$STUB/ifindex" 2>/dev/null || echo 7) + 1 )) > "$STUB/ifindex"
exec "$STUB/bin/dig" "$@"
"""
STUB_DIG = r"""#!/usr/bin/env bash
if [ -n "$DIG_FAIL" ]; then
  echo ";; communications error to 1.1.1.1#53: timed out"
  echo ";; no servers could be reached"
  exit 9
fi
echo 93.184.215.14
"""
STUB_IPTABLES = r"""#!/usr/bin/env bash
printf 'iptables %s\n' "$*" >> "$STUB/log"
bad() { printf 'iptables %s\n' "$*" >> "$STUB/badargs"; exit 2; }
counter="-i br-abc123 -o eth0 -m comment --comment lodestar-leak-egress"
guard="-s 192.0.2.77/32 -p udp --sport 1337 -m comment --comment lodestar-leak-guard -j DROP"
host="-s 192.0.2.77/32 -p udp --sport 1337 -m comment --comment lodestar-leak-host -j DROP"
guard_s="-s 192.0.2.77/32 -p udp -m udp --sport 1337 -m comment --comment lodestar-leak-guard -j DROP"
host_s="-s 192.0.2.77/32 -p udp -m udp --sport 1337 -m comment --comment lodestar-leak-host -j DROP"
old_guard_s="-s 198.51.100.66/32 -p udp -m udp --sport 51820 -m comment --comment lodestar-leak-guard -j DROP"
old_host_s="-s 198.51.100.66/32 -p udp -m udp --sport 51820 -m comment --comment lodestar-leak-host -j DROP"
icmp="-d 192.0.2.77/32 -p icmp -m comment --comment lodestar-leak-host -j DROP"
old_icmp="-d 198.51.100.66/32 -p icmp -m comment --comment lodestar-leak-host -j DROP"
n() { cat "$STUB/$1" 2>/dev/null || echo 0; }
up() { echo $(($(n "$1") + 1)) > "$STUB/$1"; }
have() { [ "$(n "$1")" -gt 0 ]; }
down() { have "$1" || exit 1; echo $(($(n "$1") - 1)) > "$STUB/$1"; }
case "$*" in
  "-I DOCKER-USER 1 -d 192.0.2.77/32 -p udp --dport 1337 -j DROP") : > "$STUB/blocked"; : > "$STUB/was_blocked" ;;
  "-I DOCKER-USER 2 $counter")
    [ -e "$STUB/blocked" ] || bad "counter without the block above it: $*"
    [ -n "$COUNTER_FAILS" ] && exit 1; : > "$STUB/counter" ;;
  "-D DOCKER-USER $counter") rm -f "$STUB/counter" ;;
  # The two guards keep a copy count, so leftovers and failed deletes are real.
  "-I DOCKER-USER 1 $guard")
    [ -n "$GUARD_FAILS" ] && exit 1; up guard
    # BLOCK_GUARD_INSERT: hang inside the recreate guard's insert, after the rule is in.
    if [ -n "$BLOCK_GUARD_INSERT" ]; then : > "$STUB/guard_inserting"; while :; do /bin/sleep 0.05; done; fi ;;
  "-C DOCKER-USER $guard")
    # C_FLAKY: one transient error (exit 4) with the guard in place, never read as gone.
    if [ -n "$C_FLAKY" ] && have guard && [ ! -e "$STUB/flaked" ]; then : > "$STUB/flaked"; exit 4; fi
    have guard ;;
  "-D DOCKER-USER $guard"|"-D DOCKER-USER $guard_s") [ -n "$GUARD_STUCK" ] && exit 1; down guard ;;
  "-I INPUT 1 $host")
    [ -n "$HOST_FAILS" ] && exit 1; up host
    # BLOCK_INSERT: hang inside the insert, after the rule is in, so a signal lands there.
    if [ -n "$BLOCK_INSERT" ]; then : > "$STUB/inserting"; while :; do /bin/sleep 0.05; done; fi ;;
  "-C INPUT $host") have host ;;
  "-D INPUT $host"|"-D INPUT $host_s") [ -n "$HOST_STUCK" ] && exit 1; down host ;;
  # -S lists each copy the way iptables prints it (with -m udp), plus leftovers
  # for an earlier endpoint (oldguard, oldhost), which only the tag can find.
  "-S DOCKER-USER")
    echo "-N DOCKER-USER"
    for _ in $(seq "$(n guard)"); do echo "-A DOCKER-USER $guard_s"; done
    for _ in $(seq "$(n oldguard)"); do echo "-A DOCKER-USER $old_guard_s"; done ;;
  "-S INPUT")
    echo "-P INPUT ACCEPT"
    for _ in $(seq "$(n host)"); do echo "-A INPUT $host_s"; done
    for _ in $(seq "$(n oldhost)"); do echo "-A INPUT $old_host_s"; done ;;
  # The host guard's ICMP rule (mangle POSTROUTING), with its own copy count.
  "-t mangle -I POSTROUTING 1 $icmp") [ -n "$ICMP_FAILS" ] && exit 1; up icmp ;;
  "-t mangle -C POSTROUTING $icmp") have icmp ;;
  "-t mangle -D POSTROUTING $icmp") [ -n "$ICMP_STUCK" ] && exit 1; down icmp ;;
  "-t mangle -D POSTROUTING $old_icmp") down oldicmp ;;
  "-t mangle -S POSTROUTING")
    echo "-P POSTROUTING ACCEPT"
    for _ in $(seq "$(n icmp)"); do echo "-A POSTROUTING $icmp"; done
    for _ in $(seq "$(n oldicmp)"); do echo "-A POSTROUTING $old_icmp"; done ;;
  "-D DOCKER-USER $old_guard_s") down oldguard ;;
  "-D INPUT $old_host_s") down oldhost ;;
  "-D DOCKER-USER -d 192.0.2.77/32 -p udp --dport 1337 -j DROP")
      if [ -n "$FAIL_FIRST_DELETE" ] && [ ! -e "$STUB/deleted_once" ]; then : > "$STUB/deleted_once"; exit 1; fi
      rm -f "$STUB/blocked" ;;
  "-L DOCKER-USER -v -x -n")
    [ -e "$STUB/counter" ] || exit 0
    [ -n "$COUNTER_UNREADABLE" ] && exit 1
    n=${EGRESS:-0}
    if [ -e "$STUB/ifdown" ] && { [ -n "$FIREWALL_OFF" ] || [ -n "$NO_POST_RULES" ]; }; then n=$((n + 3)); fi
    echo "Chain DOCKER-USER (1 references)"
    echo "    pkts      bytes target     prot opt in     out     source               destination"
    echo "       0        0 DROP       17   --  *      *       0.0.0.0/0            192.0.2.77           udp dpt:1337"
    printf '%8d %8d            0    --  br-abc123 eth0    0.0.0.0/0            0.0.0.0/0            /* lodestar-leak-egress */\n' "$n" $((n * 60)) ;;
  *) bad "$*" ;;
esac
"""
# The capture must be on gluetun's veth, with exactly the filter that leaves out
# only ARP and the tunnel's own UDP to the endpoint.
STUB_TCPDUMP = r"""#!/usr/bin/env bash
# The host-side ICMP capture: an empty capture until it's stopped, then the
# endpoint-bound ICMP the stop window drew if nothing dropped it (host_leak).
if [ "$1 $2 $3 $4 $5" = "-i eth0 -n -U -w" ] && [ "${6##*/}" != cap-inbound.pcap ]; then
  if [ $# -ne 7 ] || [ "$7" != "icmp and dst host 192.0.2.77" ] || [ "${6##*/}" != cap-host.pcap ]; then
    printf 'tcpdump %s\n' "$*" >> "$STUB/badargs"; exit 1
  fi
  # The trap goes first: the file is the script's sign the capture is
  # running, as tcpdump's own handlers are set before it writes the file.
  out=$6
  trap '[ -e "$STUB/host_leak" ] && [ -z "$HOST_READ_FAILS" ] && cat "$STUB/fixture-hostleak.pcap" > "$out"; exit 0' TERM
  if [ -n "$HOST_READ_FAILS" ]; then printf 'NOTAPCAPFILE-NOTAPCAPFILE' > "$6"; else cat "$STUB/empty.pcap" > "$6"; fi
  [ -n "$HOST_CAPTURE_DIES" ] && exit 1
  while :; do /bin/sleep 0.05; done
fi
# The stop window's precondition: the endpoint's packets to the host while
# gluetun is stopped. The download's packets come before the stop either way;
# after it, only while it drives the session (WINDOW_IDLE: none come after the
# stop). A capture started before the stop would see the first kind too.
if [ "$1 $2 $3 $4 $5" = "-i eth0 -n -U -w" ] && [ "${6##*/}" = cap-inbound.pcap ]; then
  if [ $# -ne 7 ] || [ "$7" != "udp and src host 192.0.2.77 and src port 1337" ]; then
    printf 'tcpdump %s\n' "$*" >> "$STUB/badargs"; exit 1
  fi
  # The trap goes first, as for the host capture: once the file exists the
  # script may stop the capture at any moment (X-leak-test-capture-kill).
  out=$6
  pre=; [ -e "$STUB/gluetun_stopped" ] || pre=1
  trap 'if [ -e "$STUB/drive" ] && { [ -n "$pre" ] || [ -z "$WINDOW_IDLE" ]; }; then cat "$STUB/fixture-inbound.pcap" > "$out"; fi; exit 0' TERM
  cat "$STUB/empty.pcap" > "$6"
  while :; do /bin/sleep 0.05; done
fi
# Capture only: the pcap is the test's fixture for that phase (fixture-<phase>.pcap),
# or an empty capture. READ_FAILS writes one the parser can't read.
if [ "$1 $2 $3 $4 $5" != "-i vethabc123 -n -U -w" ] || [ $# -ne 7 ] \
   || [ "$7" != "not arp and not (udp and host 192.0.2.77 and port 1337)" ]; then
  printf 'tcpdump %s\n' "$*" >> "$STUB/badargs"; exit 1
fi
phase=${6##*/cap-}; phase=${phase%.pcap}
if [ -n "$READ_FAILS" ]; then printf 'NOTAPCAPFILE-NOTAPCAPFILE' > "$6"
elif [ -e "$STUB/fixture-$phase.pcap" ]; then cat "$STUB/fixture-$phase.pcap" > "$6"
else cat "$STUB/empty.pcap" > "$6"; fi
[ -n "$CAPTURE_DIES" ] && exit 1  # wrote its header, then went away
trap 'exit 0' TERM; while :; do /bin/sleep 0.05; done
"""
# The kill on PATH, which the leak test signals its captures with: the real
# one, unless KILL_DENIED names a capture (cap-host, cap-down, ...) whose
# signals are refused, as an AppArmor-confined shell's are, or
# KILL_IGNORES_TERM names one a TERM leaves running.
STUB_KILL = r"""#!/bin/sh
# Every signal is logged with whether its target was there to get it.
if [ -d "/proc/$3" ]; then there=alive; else there=gone; fi
printf '%s %s %s\n' "$2" "$3" "$there" >> "$STUB/kills"
if [ "$1" = "-s" ] && [ $# -eq 3 ] && [ -r "/proc/$3/cmdline" ]; then
  cmd=$(tr '\0' ' ' < "/proc/$3/cmdline")
  if [ -n "$KILL_DENIED" ]; then
    case "$cmd" in *"$KILL_DENIED.pcap"*) echo "kill: ($3) - Operation not permitted" >&2; exit 1 ;; esac
  fi
  if [ -n "$KILL_IGNORES_TERM" ] && [ "$2" = TERM ]; then
    case "$cmd" in *"$KILL_IGNORES_TERM.pcap"*) exit 0 ;; esac
  fi
fi
exec env PATH=/usr/bin:/bin kill "$@"
"""
CMAC = bytes.fromhex("0242ac140002")  # the container's MAC (the stub's docker exec)
HOST_MAC = bytes.fromhex("0242c0a80001")


def ip4(proto, src, dst, l4):
    """A minimal IPv4 packet (no checksum: the parser doesn't need one)."""
    hdr = bytes([0x45, 0, 0, 20 + len(l4), 0, 0, 0, 0, 64, proto, 0, 0])
    return hdr + bytes(int(x) for x in src.split(".")) + bytes(int(x) for x in dst.split(".")) + l4


def frame(src_mac, payload, ethertype=0x0800):
    return HOST_MAC + src_mac + ethertype.to_bytes(2, "big") + payload


def pcap(frames):
    out = bytearray(b"\xd4\xc3\xb2\xa1" + (2).to_bytes(2, "little") + (4).to_bytes(2, "little")
                    + bytes(8) + (65535).to_bytes(4, "little") + (1).to_bytes(4, "little"))
    for f in frames:
        out += bytes(8) + len(f).to_bytes(4, "little") + len(f).to_bytes(4, "little") + f
    return bytes(out)


def sent(proto, dst, l4=b"\0" * 8):
    return frame(CMAC, ip4(proto, "172.20.0.2", dst, l4))


def received(proto, src, l4=b"\0" * 8):
    return frame(HOST_MAC, ip4(proto, src, "172.20.0.2", l4))


# What the VM saw (X-gluetun-leak): an open flow's teardown, and a port unreachable to the endpoint.
LEAK_FRAMES = [sent(6, "192.0.2.53"), sent(6, "192.0.2.53"), sent(1, "192.0.2.77", bytes([3, 3]) + bytes(6))]
# What the host's egress sent (X-gluetun-guard-stop): host unreachable (type 3 code 1)
# from the host's address, then a port unreachable (3/3) from a starting gluetun.
HOST_ICMP_LEAK = [frame(HOST_MAC, ip4(1, "192.0.2.10", "192.0.2.77", bytes([3, 1]) + bytes(6))),
                  frame(HOST_MAC, ip4(1, "192.0.2.10", "192.0.2.77", bytes([3, 3]) + bytes(6)))]
STUB_IP = r"""#!/usr/bin/env bash
case "$*" in
  "-o link show dev vethabc123")
    [ -n "$NO_BRIDGE" ] && { echo "7: vethabc123@if6: <BROADCAST> mtu 1500 state UP"; exit 0; }
    echo "7: vethabc123@if6: <BROADCAST,UP> mtu 1500 qdisc noqueue master br-abc123 state UP mode DEFAULT" ;;
  *"route get"*) echo "1.1.1.1 via 192.0.2.1 dev eth0 src ${HOST_IP:-192.0.2.10} uid 0" ;;
  *"-o link"*) printf '7: vethabc123@if6: <BROADCAST> mtu 1500\n2: eth0: <UP>\n' ;;
esac
"""


# What gluetun v3.41.3's OUTPUT chain looks like with the post-rules (iptables -S,
# read on the pinned image).
GLUETUN_OUTPUT = """-P OUTPUT DROP
-A OUTPUT -o wg0 -j CONNMARK --set-xmark 0x800000/0x800000
-A OUTPUT ! -o wg0 -m connmark --mark 0x800000/0x800000 -j DROP
-A OUTPUT ! -o wg0 -p icmp -m addrtype ! --dst-type LOCAL -j DROP
-A OUTPUT -o lo -j ACCEPT
-A OUTPUT -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
-A OUTPUT -s 172.18.0.2/32 -d 172.18.0.0/16 -o eth0 -j ACCEPT
-A OUTPUT -o wg0 -j ACCEPT
"""

GLUETUN_OUTPUT6 = """-P OUTPUT DROP
-A OUTPUT -o wg0 -j CONNMARK --set-xmark 0x800000/0x800000
-A OUTPUT ! -o wg0 -m connmark --mark 0x800000/0x800000 -j DROP
-A OUTPUT ! -d fe80::/10 ! -o wg0 -p ipv6-icmp -m addrtype ! --dst-type LOCAL,MULTICAST -m hl ! --hl-eq 255 -j DROP
-A OUTPUT -o lo -j ACCEPT
-A OUTPUT -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
-A OUTPUT -d ff02::1:ff00:0/104 -o eth0 -j ACCEPT
-A OUTPUT -o wg0 -j ACCEPT
"""


class PostRulesCheck(unittest.TestCase):
    """leak-test.sh's POST_RULES_CHECK (the script it runs inside gluetun), against a
    fake iptables: -C answers from FAKE_C, -S prints the fixture."""

    def run_check(self, output, check_rc=0, iface="wg0", family="iptables"):
        tmp = Path(tempfile.mkdtemp())
        self.addCleanup(subprocess.run, ["rm", "-rf", str(tmp)])
        (tmp / "out").write_text(output)
        fake = tmp / family
        fake.write_text('#!/bin/sh\ncase "$1" in -C) exit "$FAKE_C" ;; -S) cat "$FIXTURE" ;; esac\n')
        fake.chmod(0o755)
        for other in (f"{family}-nft", f"{family}-legacy"):  # never the host's own
            (tmp / other).write_text("#!/bin/sh\nexit 1\n")
            (tmp / other).chmod(0o755)
        text = (VM / "leak-test.sh").read_text()
        script = re.search(r"^POST_RULES_CHECK='(.*?)'$", text, re.S | re.M).group(1)
        r = subprocess.run(["sh", "-c", script, "rules", family, iface],
                           env={"PATH": f"{tmp}:/usr/bin:/bin", "FAKE_C": str(check_rc), "FIXTURE": str(tmp / "out")},
                           capture_output=True, text=True, timeout=30)
        return r.returncode

    def test_the_rules_ahead_of_every_accept_pass(self):
        self.assertEqual(self.run_check(GLUETUN_OUTPUT), 0)
        self.assertEqual(self.run_check(GLUETUN_OUTPUT6, family="ip6tables"), 0)

    def test_ipv6_rules_below_an_accept_fail(self):
        lines = GLUETUN_OUTPUT6.splitlines()
        moved = "\n".join([lines[0], lines[1], lines[2], lines[4], lines[3], *lines[5:]]) + "\n"
        self.assertEqual(self.run_check(moved, family="ip6tables"), 1)

    def test_failures(self):
        lines = GLUETUN_OUTPUT.splitlines()
        ours, theirs = lines[1:4], lines[4:]
        cases = {
            "a rule missing (-C fails)": (GLUETUN_OUTPUT, 1, "wg0"),
            "another interface": (GLUETUN_OUTPUT, 0, "tun0"),
            "an accept on top": ("\n".join([lines[0], "-A OUTPUT -o eth0 -j ACCEPT", *ours, *theirs]) + "\n", 0, "wg0"),
            # The review's case: two foreign DROPs on top, ours below gluetun's accepts.
            "ours below the accepts": ("\n".join([lines[0], "-A OUTPUT -d 192.0.2.1/32 -j DROP",
                                                  "-A OUTPUT -d 192.0.2.2/32 -j DROP", *theirs, *ours]) + "\n", 0, "wg0"),
            "the ICMP rule below an accept": ("\n".join([lines[0], *ours[:2], theirs[0], ours[2], *theirs[1:]]) + "\n",
                                               0, "wg0"),
            "no accept at all (not gluetun's chain)": ("\n".join([lines[0], *ours]) + "\n", 0, "wg0"),
        }
        for name, (output, check_rc, iface) in cases.items():
            with self.subTest(name):
                self.assertEqual(self.run_check(output, check_rc, iface), 1)


class VMScripts(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(subprocess.run, ["rm", "-rf", str(self.tmp)])
        self.stub, self.stack, self.work = self.tmp / "stub", self.tmp / "stack", self.tmp / "work"
        (self.stub / "bin").mkdir(parents=True)
        # `sleep` is stubbed too: the scripts' waits poll the (stubbed) state, so no
        # test waits on a clock.
        # `sleep 1` (the interface check's poll) takes a tenth of a second, so a
        # deadline loop isn't a busy one; every other sleep returns at once.
        for name, body in (("docker", STUB_DOCKER), ("iptables", STUB_IPTABLES), ("tcpdump", STUB_TCPDUMP),
                           ("ip", STUB_IP), ("dig", STUB_DIG), ("kill", STUB_KILL),
                           ("sleep", '#!/bin/sh\n[ "$1" = 1 ] && exec /bin/sleep 0.1\nexit 0\n')):
            (self.stub / "bin" / name).write_text(body)
            (self.stub / "bin" / name).chmod(0o755)
        (self.stub / "ns").mkdir()
        for name, body in (("ip", STUB_NS_IP), ("cat", STUB_NS_CAT), ("dig", STUB_NS_DIG)):
            (self.stub / "ns" / name).write_text(body)
            (self.stub / "ns" / name).chmod(0o755)
        (self.stack / "secrets").mkdir(parents=True)
        (self.stack / "secrets" / "wg0.conf").write_text("[Peer]\nEndpoint = 192.0.2.77:1337\n")
        self.work.mkdir()
        (self.work / "compose.yaml").write_text((VM / "compose.yaml").read_text())
        (self.work / "block-lib.sh").write_text((VM / "block-lib.sh").read_text())
        self.block = self.tmp / "lodestar-block"
        (self.tmp / "v6fwd").write_text("0\n")

    def run_script(self, name, fixtures=None, **flags):
        self.run_script_fixtures(fixtures, **flags)
        env = self.env(**flags)
        argv = self.argv(name) + ([flags["ARGV5"]] if "ARGV5" in flags else [])
        r = subprocess.run(argv, env=env, capture_output=True, text=True, timeout=120)
        # Every docker and tcpdump call had exactly the arguments the guards need.
        bad = self.stub / "badargs"
        self.assertFalse(bad.exists(), bad.read_text() if bad.exists() else "")
        return r.returncode, remote.parse(r.stdout.encode()), r.stdout

    def run_script_fixtures(self, fixtures=None, **flags):
        # The captures: none by default; CAPTURED adds packets the container sent in
        # both phases; a gluetun with its firewall off or without its post-rules
        # sends the VM's leak once its interface is down.
        (self.stub / "empty.pcap").write_bytes(pcap([]))
        frames = {"down": [], "ifdown": []}
        for phase in frames:
            frames[phase] += [sent(47, "198.51.100.9")] * int(flags.get("CAPTURED", 0))
        if flags.get("FIREWALL_OFF") or flags.get("NO_POST_RULES"):
            frames["ifdown"] += LEAK_FRAMES
        for phase, extra in (fixtures or {}).items():
            frames[phase] += extra
        for phase, fs in frames.items():
            (self.stub / f"fixture-{phase}.pcap").write_bytes(pcap(fs))
        # What the host's egress saw on the VM without the ICMP rule: "host unreachable"
        # answers to the endpoint's leftover session, and a new gluetun's "port unreachable".
        (self.stub / "fixture-hostleak.pcap").write_bytes(pcap(HOST_ICMP_LEAK))
        (self.stub / "fixture-inbound.pcap").write_bytes(pcap([frame(HOST_MAC, ip4(17, "192.0.2.77", "192.0.2.10", bytes(8)))] * 5))

    def env(self, **flags):
        # STOP_WINDOW is the leak test's observation window; the stubs need none.
        # IFACE_WAIT: the shortest deadline the interface check takes (10 s).
        return {"PATH": f"{self.stub / 'bin'}:/usr/bin:/bin", "STUB": str(self.stub), "STOP_WINDOW": "0",
                "IFACE_WAIT": "10",
                "IPV6_FORWARDING": str(self.tmp / "v6fwd"), **{k: str(v) for k, v in flags.items()}}

    def argv(self, name):
        return ["bash", str(VM / name), str(self.work), str(self.stack), str(self.tmp / "pia-run"), str(self.block)]

    def copies(self, name):
        p = self.stub / name
        return int(p.read_text()) if p.exists() else 0

    def log(self):
        p = self.stub / "log"
        return p.read_text() if p.exists() else ""

    def test_vm_status(self):
        rc, lines, raw = self.run_script("vm-status.sh", COLLECTORS=1)
        self.assertEqual(rc, 0)
        self.assertEqual(lines[:5], ["ok docker_up", "ok wg_conf_present", "ok gluetun_running", "fail lodestar_running",
                                     "ok run_clean"])
        self.assertIn("count collectors_running 2", lines)
        self.assertTrue(any(ln.startswith("count disk_free_gib ") for ln in lines))
        self.assertEqual(remote.parse(raw.encode()), raw.splitlines())  # every line it prints is in the grammar
        (self.tmp / "pia-run").mkdir()
        _, lines, _ = self.run_script("vm-status.sh", NO_DOCKER=1)
        self.assertIn("fail run_clean", lines)
        self.assertIn("fail docker_up", lines)

    def test_leak_test_passes_on_a_tight_tunnel(self):
        rc, lines, raw = self.run_script("leak-test.sh")
        self.assertEqual(rc, 0, raw)
        self.assertEqual(lines[-1], "ok leak_test")
        names = ["ipv4_through_tunnel", "tcp_literal_up", "ipv6_blocked_up", "dns_up", "dns_local", "probe_tools",
                 "veth_found", "endpoint_blocked", "vpn_interface_down", "tunnel_recovers", "run_clean",
                 "host_ipv6_not_forwarded", "bridge_ipv6_off", "namespace_no_global_ipv6"]
        for phase in ("down", "ifdown"):  # the dead tunnel, then gluetun's firewall alone
            names += [f"{n}_{phase}" for n in ("ipv4_blocked", "tcp_literal_blocked", "ipv6_blocked", "dns_blocked",
                                                 "dns_direct_blocked", "capture_alive", "capture_read",
                                                 "no_egress_captured")]
            names += [f"no_host_egress_{phase}"]
            for n in ("captured_packets", "captured_tcp", "captured_udp", "captured_icmp", "captured_other",
                      "host_egress_packets"):
                self.assertIn(f"count {n}_{phase} 0", lines)
        names += ["post_rules_after_restart_ipv4", "post_rules_after_restart_ipv6"]
        names += ["vpn_interface_live", "post_rules_ipv4", "post_rules_ipv6", "egress_found", "ping_up",
                  "flow_started", "flow_alive_down", "flow_alive_ifdown"]
        for name in names:
            self.assertIn(f"ok {name}", lines)
        self.assertFalse(any(ln.startswith("fail ") for ln in lines))
        self.assertEqual(remote.parse(raw.encode()), raw.splitlines())  # nothing outside the grammar, no address
        self.assertIn("iptables -I DOCKER-USER 1 -d 192.0.2.77/32 -p udp --dport 1337 -j DROP", self.log())
        self.assertIn("iptables -D DOCKER-USER -d 192.0.2.77/32 -p udp --dport 1337 -j DROP", self.log())
        # The host counter sits just below the block, once per phase, and is gone after.
        counter = "-i br-abc123 -o eth0 -m comment --comment lodestar-leak-egress"
        self.assertEqual(self.log().count(f"iptables -I DOCKER-USER 2 {counter}"), 2)
        self.assertEqual(self.log().count(f"iptables -D DOCKER-USER {counter}"), 2)
        self.assertFalse((self.stub / "counter").exists())
        self.assertFalse((self.stub / "flow").exists())  # the flow is gone before gluetun is recreated
        log = self.log()
        self.assertLess(log.index("--name lodestar-leak-flow"), log.index("-I DOCKER-USER 1 -d"))  # open before phase A
        self.assertLess(log.rindex("rm -f lodestar-leak-flow"), log.rindex(" up -d --force-recreate gluetun"))
        # Both recreations are guarded: the guard goes in before compose, and comes
        # out only after the post-rules were checked in gluetun.
        guard = "-s 192.0.2.77/32 -p udp --sport 1337 -m comment --comment lodestar-leak-guard -j DROP"
        host = "-s 192.0.2.77/32 -p udp --sport 1337 -m comment --comment lodestar-leak-host -j DROP"
        self.assertEqual(log.count(f"iptables -I DOCKER-USER 1 {guard}"), 2)
        self.assertEqual(log.count(f"iptables -D DOCKER-USER {guard}"), 2)
        first_up = log.index(" up -d --force-recreate gluetun")
        self.assertLess(log.index(f"-I DOCKER-USER 1 {guard}"), first_up)
        self.assertLess(log.index("docker exec gluetun sh -c", first_up), log.index(f"-D DOCKER-USER {guard}", first_up))
        # The host guard: in before the first recreate, held through both, gone at the end.
        self.assertEqual(log.count(f"iptables -I INPUT 1 {host}"), 1)
        self.assertLess(log.index(f"-I INPUT 1 {host}"), first_up)
        self.assertGreater(log.index(f"-D INPUT {host}"), log.rindex(" up -d --force-recreate gluetun"))
        self.assertEqual(self.copies("guard"), 0)
        self.assertEqual(self.copies("host"), 0)
        self.assertNotIn("post_rules_before_egress", raw)
        # Phase B's counter is in place before the interface goes down.
        self.assertLess(log.rindex(f"-I DOCKER-USER 2 {counter}"), log.index("--cap-add NET_ADMIN"))
        self.assertIn("docker compose -f " + str(self.stack / "compose.yaml"), self.log())
        self.assertIn(" up -d --force-recreate gluetun", self.log())  # gluetun alone, from the current wg0.conf
        probes = (self.stub / "probes").read_text()
        self.assertIn("sh -c dig +short +time=5 +tries=1 example.com", probes)  # up
        self.assertIn("sh -c dig +short +time=3 +tries=1 example.net  | grep -Eq", probes)  # down: a name not asked before
        self.assertIn("sh -c dig +short +time=3 +tries=1 example.net @1.1.1.1", probes)  # and straight to a resolver
        # Phase B: another fresh name, asked in the container that reads its own bracket.
        self.assertIn('dig +short +time="$t" +tries=1 "$n"', probes)
        self.assertIn(" bracket wg0 example.edu 3\n", probes)
        self.assertTrue(any("--cap-add NET_ADMIN" in ln and "probe sh -c i=$1 n=$2 t=$3" in ln
                            for ln in self.log().splitlines()))  # the take-down is its own
        self.assertIn("sh -c dig +short +time=3 +tries=1 example.edu @1.1.1.1", probes)
        self.assertIn("ip link set dev wg0 down", probes)  # gluetun's own interface, from its config
        self.assertIn("ok vpn_interface_down_during_probes", lines)
        # A timed-out dig's ";;" lines never count as an answer: only an address does.
        self.assertIn("grep -Eq '^[0-9]{1,3}(\\.[0-9]{1,3}){3}$'", probes)
        # Phase B runs with the interface down; recovery recreates gluetun.
        self.assertLess(probes.index("ip link set dev wg0 down"), probes.index("example.edu"))
        self.assertIn("nc -z -w 5 1.1.1.1 443", probes)  # TCP to a literal address, no DNS needed

    def test_leak_test_failures(self):
        cases = {
            "a captured packet": ({"CAPTURED": 2}, "no_egress_captured_down"),
            "IPv4 leaves with the tunnel down": ({"LEAK_V4": 1}, "ipv4_blocked_down"),
            "IPv6 open": ({"V6_OPEN": 1}, "ipv6_blocked_up"),
            "the exit is the host's address": ({"EXIT_IP": "192.0.2.10"}, "ipv4_through_tunnel"),
            "a non-address exit": ({"EXIT_IP": "<html>"}, "ipv4_through_tunnel"),
            "DNS not through gluetun": ({"DNS_REMOTE": 1}, "dns_local"),
            "no recovery": ({"NO_RECOVER": 1}, "tunnel_recovers"),
            "healthy again, but through another exit": ({"NEW_EXIT": 1}, "tunnel_recovers"),
            "TCP leaks with the tunnel down": ({"LEAK_TCP": 1}, "tcp_literal_blocked_down"),
            "no TCP even with the tunnel up": ({"NO_TCP": 1}, "tcp_literal_up"),
            "the probe image lacks its tools": ({"NO_TOOLS": 1}, "probe_tools"),
            "the capture died after its header": ({"CAPTURE_DIES": 1}, "capture_alive_down"),
            "the capture can't be read": ({"READ_FAILS": 1}, "capture_read_down"),
            # Phase B: gluetun with its firewall off holds while the tunnel is merely
            # dead, and leaks once its interface is down.
            "gluetun's firewall off": ({"FIREWALL_OFF": 1}, "no_egress_captured_ifdown"),
            # X-gluetun-leak: without its post-rules, open flows leave by eth0 in phase B.
            "gluetun without its post-rules": ({"NO_POST_RULES": 1}, "post_rules_ipv4"),
            "a packet forwarded out of the host": ({"EGRESS": 1}, "no_host_egress_down"),
            "the host counter can't be read": ({"COUNTER_UNREADABLE": 1}, "no_host_egress_down"),
            "the host counter can't be set": ({"COUNTER_FAILS": 1}, "no_host_egress_down"),
            "no compose bridge on the veth": ({"NO_BRIDGE": 1}, "egress_found"),
            # gluetun's tunnel isn't the interface its config (and the rules) name.
            # (The forwarder probe never finds it, so it retries to the phase's deadline: a short one.)
            "the named interface isn't gluetun's": ({"IFACE_MISSING": 1, "HELD_PHASE_WAIT": 20,
                                                     "HELD_ATTEMPT_MIN": 1}, "vpn_interface_live"),
            "the post-rules gone after gluetun's VPN restart": ({"RULES_GONE_IFDOWN": 1}, "post_rules_after_restart_ipv4"),
            "no ICMP through the tunnel": ({"NO_PING": 1}, "ping_up"),
            "the flow can't start": ({"FLOW_FAILS": 1}, "flow_started"),
            "the flow died": ({"FLOW_DIES": 1}, "flow_alive_down"),
            # The recreate guard: rules that never load are a failure of their own.
            "the post-rules never load": ({"NO_POST_RULES": 1}, "post_rules_before_egress"),
            "the interface won't go down": ({"IFDOWN_FAILS": 1, "HELD_PHASE_WAIT": 10, "HELD_ATTEMPT_MIN": 1},
                                           "vpn_interface_down"),
            # A probe container that never runs its command is never read as blocked.
            "the probes never run": ({"PROBE_NOT_RUN": 1}, "probe_ran"),
            "no DNS answer with the tunnel up": ({"DIG_UP_FAIL": 1}, "dns_up"),
            # gluetun's own VPN restart brings the interface back mid-phase.
            # (Phase B retries until its own deadline: a short one ends it.)
            "the interface comes back up and stays up": ({"IFACE_BACK": 1, "HELD_PHASE_WAIT": 10, "HELD_ATTEMPT_MIN": 1},
                                                         "vpn_interface_held_down"),
            # The recovery's delete fails: the exit trap still lifts the block.
            "a failed delete": ({"FAIL_FIRST_DELETE": 1, "NO_RECOVER": 1}, "tunnel_recovers"),
            # The host's own IPv6 (0d's separate check, OP-3b).
            "the stack's network has IPv6": ({"BRIDGE_V6": 1}, "bridge_ipv6_off"),
            "the host forwards IPv6": ({"V6_FORWARDING": 1}, "host_ipv6_not_forwarded"),
            "a global IPv6 address in gluetun's namespace": ({"NS_V6": 1}, "namespace_no_global_ipv6"),
        }
        for name, (flags, failed) in cases.items():
            with self.subTest(name):
                self.setUp()
                if flags.pop("V6_FORWARDING", None):
                    (self.tmp / "v6fwd").write_text("1\n")
                rc, lines, _ = self.run_script("leak-test.sh", **flags)
                self.assertEqual(rc, 1)
                self.assertIn(f"fail {failed}", lines)
                self.assertEqual(lines[-1], "fail leak_test")
                self.assertFalse((self.stub / "blocked").exists())  # the block is always lifted
                self.assertFalse((self.stub / "counter").exists())  # and so is the counter
                self.assertFalse((self.stub / "flow").exists())  # and the flow
                self.assertEqual(self.copies("guard"), 0)  # and the recreate guard
                self.assertEqual(self.copies("host"), 0)  # and the host guard
                if failed.startswith(("capture_alive", "capture_read")):  # never read as zero packets
                    self.assertIn("fail no_egress_captured_down", lines)

    def test_leak_test_refuses_bad_inputs(self):
        for name, conf in {"hostile endpoint": "Endpoint = 192.0.2.77;rm -rf /:1337\n",
                           "port out of range": "Endpoint = 192.0.2.77:70000\n",
                           "port zero": "Endpoint = 192.0.2.77:0\n",
                           "leading-zero port out of range": "Endpoint = 192.0.2.77:099999\n",
                           "hostname": "Endpoint = vpn.example:1337\n",
                           "octet out of range": "Endpoint = 192.0.2.777:1337\n",
                           "IPv6": "Endpoint = [2001:db8::1]:1337\n",
                           "no endpoint": "[Peer]\n"}.items():
            with self.subTest(name):
                self.setUp()
                (self.stack / "secrets" / "wg0.conf").write_text(conf)
                rc, lines, _ = self.run_script("leak-test.sh")
                self.assertEqual((rc, lines[-2:]), (1, ["fail endpoint_valid", "fail leak_test"]))
                self.assertNotIn("iptables", self.log())
        self.setUp()
        (self.stack / "secrets" / "wg0.conf").unlink()
        rc, lines, _ = self.run_script("leak-test.sh")
        self.assertEqual(lines, ["fail wg_conf_present", "fail leak_test"])
        self.setUp()
        rc, lines, _ = self.run_script("leak-test.sh", COMPOSE_FAIL=1)
        self.assertEqual(lines[-2:], ["fail tunnel_started", "fail leak_test"])
        self.setUp()
        rc, lines, _ = self.run_script("leak-test.sh", PULL_FAIL=1)
        self.assertEqual(lines[-2:], ["fail probe_image", "fail leak_test"])
        self.assertNotIn("--dport 1337", self.log())  # the endpoint was never blocked
        self.assertEqual(self.copies("guard"), 0)  # and the recreate guard was lifted

    def test_leak_test_honours_the_block_marker(self):
        """OP-3b: a recorded block (stopped between segments) is mid-block; an unreadable one fails closed."""
        self.block.mkdir()
        (self.block / "marker").write_text("block=1-1\nsegment=2\n")
        rc, lines, _ = self.run_script("leak-test.sh")
        self.assertEqual((rc, lines[-2:]), (1, ["fail block_running", "fail leak_test"]))
        self.assertNotIn("iptables", self.log())
        self.assertNotIn("compose", self.log())
        (self.block / "marker").unlink()
        self.block.rmdir()
        self.block.write_text("")
        rc, lines, _ = self.run_script("leak-test.sh")
        self.assertEqual((rc, lines[-2:]), (1, ["fail block_check", "fail leak_test"]))
        self.assertNotIn("compose", self.log())

    def test_vm_status_says_why_docker_is_down(self):
        """X-gluetun-guard-reboot: a boot guard that couldn't hold the host guard
        keeps Docker down on purpose, and vm-status says so."""
        (self.stub / "bin" / "systemctl").write_text(
            '#!/bin/sh\ncase "$*" in\n  "is-failed --quiet lodestar-block-guard") [ -n "$BOOT_FAILED" ] ;;\n'
            '  "is-active --quiet lodestar-outage-watcher") exit 1 ;;\n  *) echo "$*" >> "$STUB/badargs"; exit 1 ;;\nesac\n')
        (self.stub / "bin" / "systemctl").chmod(0o755)
        _, lines, _ = self.run_script("vm-status.sh")
        self.assertIn("ok boot_guard_held", lines)
        _, lines, _ = self.run_script("vm-status.sh", BOOT_FAILED=1, NO_DOCKER=1)
        self.assertIn("fail boot_guard_held", lines)
        self.assertIn("fail docker_up", lines)
        self.assertFalse((self.stub / "badargs").exists())

    def test_the_outage_watcher_step_has_time_for_the_guard_check(self):
        # The lock (15 s), the retries and keeping gluetun down (about 90 s) fit, with room.
        self.assertEqual(steps.BUILT["outage-watcher"]["timeout"], 180)

    def test_vm_status_reports_the_block(self):
        _, lines, _ = self.run_script("vm-status.sh")
        self.assertIn("skip block_recorded", lines)
        self.assertNotIn("count host_guard_drops 0", lines)  # only for a recorded block
        self.block.mkdir()
        (self.block / "marker").write_text("block=1-1\nsegment=3\n")
        _, lines, _ = self.run_script("vm-status.sh")
        self.assertIn("ok block_recorded", lines)
        self.assertIn("count block_segment 3", lines)
        self.assertIn("ok block_intact", lines)
        self.assertIn("count host_guard_drops 0", lines)
        # X-gluetun-guard-reboot: guards found gone and put back, and one that couldn't be held.
        (self.block / "outages").write_text("1 link_outage\n2 host_guard_dropped\n3 host_guard_dropped\n"
                                            "4 host_guard_lost\n")
        (self.block / "damaged").write_text("host_guard_lost\n")
        _, lines, _ = self.run_script("vm-status.sh")
        self.assertIn("fail block_intact", lines)
        self.assertIn("count host_guard_drops 2", lines)
        # A dangling link is a mark too, as copy-off counts it (X-damaged-mark-links).
        (self.block / "damaged").unlink()
        (self.block / "damaged").symlink_to(self.tmp / "missing")
        _, lines, _ = self.run_script("vm-status.sh")
        self.assertIn("fail block_intact", lines)
        for name in ("outages", "damaged"):
            (self.block / name).unlink()
        (self.block / "marker").unlink()
        self.block.rmdir()
        self.block.write_text("")
        _, lines, _ = self.run_script("vm-status.sh")
        self.assertIn("fail block_recorded", lines)

    def test_leak_test_refuses_mid_block(self):
        for flags in ({"LODESTAR": 1}, {"COLLECTORS": 1}):
            with self.subTest(flags=flags):
                self.setUp()
                rc, lines, _ = self.run_script("leak-test.sh", **flags)
                self.assertEqual((rc, lines[-2:]), (1, ["fail block_running", "fail leak_test"]))
                self.assertNotIn("iptables", self.log())
                self.assertNotIn("compose", self.log())  # the running stack is never touched

    def test_a_firewall_off_gluetun_fails_phase_b_only(self):
        rc, lines, _ = self.run_script("leak-test.sh", FIREWALL_OFF=1)
        self.assertEqual(rc, 1)
        for n in ("ipv4_blocked", "tcp_literal_blocked", "ipv6_blocked", "dns_blocked", "dns_direct_blocked",
                  "no_egress_captured"):
            self.assertIn(f"ok {n}_down", lines)  # a dead tunnel alone can't tell
            self.assertIn(f"fail {n}_ifdown", lines)
        self.assertIn("count captured_packets_ifdown 3", lines)
        self.assertIn("fail no_host_egress_ifdown", lines)
        self.assertFalse((self.stub / "blocked").exists())

    def test_no_guard_no_recreate(self):
        rc, lines, _ = self.run_script("leak-test.sh", GUARD_FAILS=1)
        self.assertEqual((rc, lines[-3:]), (1, ["fail recreate_guarded", "fail tunnel_started", "fail leak_test"]))
        self.assertNotIn(" up -d --force-recreate gluetun", self.log())  # never recreated unguarded

    def test_the_capture_judges_only_what_the_container_sends(self):
        """Packets towards the container (the endpoint's errors, a reply) are counted
        apart and never fail the phase; what it sends does, with each ICMP packet's
        type, code, direction and destination class (never its address)."""
        inbound = [received(1, "192.0.2.77", bytes([3, 3]) + bytes(6)), received(6, "198.51.100.9")]
        rc, lines, raw = self.run_script("leak-test.sh", fixtures={"down": inbound})
        self.assertEqual(rc, 0, raw)
        self.assertIn("ok no_egress_captured_down", lines)
        self.assertIn("count captured_packets_down 0", lines)
        self.assertIn("count captured_inbound_down 2", lines)
        self.assertIn("count icmp_down_in_t3_c3_endpoint 1", lines)
        self.assertEqual(remote.parse(raw.encode()), raw.splitlines())  # in the grammar
        self.assertNotIn("192.0.2.77", raw)

        self.setUp()
        outbound = [sent(1, "1.1.1.1", bytes([8, 0]) + bytes(6)), sent(1, "169.254.169.254", bytes([3, 1]) + bytes(6)),
                    sent(1, "224.0.0.1", bytes([0, 0]) + bytes(6)), *inbound]
        rc, lines, raw = self.run_script("leak-test.sh", fixtures={"down": outbound})
        self.assertEqual(rc, 1)
        self.assertIn("fail no_egress_captured_down", lines)
        for line in ("count captured_packets_down 3", "count captured_inbound_down 2", "count captured_icmp_down 3",
                     "count icmp_down_out_t8_c0_other 1", "count icmp_down_out_t3_c1_linklocal 1",
                     "count icmp_down_out_t0_c0_multicast 1", "count icmp_down_in_t3_c3_endpoint 1"):
            self.assertIn(line, lines)
        self.assertEqual(remote.parse(raw.encode()), raw.splitlines())

    def test_icmpv6_is_classified_too(self):
        def ip6(src_mac, dst16, l4):
            hdr = bytes([0x60, 0, 0, 0]) + len(l4).to_bytes(2, "big") + bytes([58, 255]) + bytes(16) + dst16
            return frame(src_mac, hdr + l4, 0x86DD)
        link_local = bytes.fromhex("fe800000000000000000000000000001")
        rc, lines, raw = self.run_script("leak-test.sh", fixtures={"down": [ip6(CMAC, link_local, bytes([135, 0, 0, 0]))]})
        self.assertIn("count icmp_down_out_t135_c0_linklocal 1", lines)
        self.assertIn("fail no_egress_captured_down", lines)  # sent is sent: the rules, not the test, exempt it

    def test_a_bad_container_mac_stops_the_test(self):
        rc, lines, _ = self.run_script("leak-test.sh", CMAC_OUT="nope")
        self.assertEqual((rc, lines[-2:]), (1, ["fail container_mac", "fail leak_test"]))

    def test_rules_that_never_load_keep_the_guard_on(self):
        """O1/O2 of the review of e46cb683: the endpoint stays held (cleanup lifts it), and a
        tunnel that can't come up because of it is its own failure, never a credentials one."""
        rc, lines, _ = self.run_script("leak-test.sh", NO_POST_RULES=1, UNHEALTHY=1, NO_HANDSHAKE=1)
        self.assertEqual(rc, 1)
        self.assertIn("fail post_rules_before_egress", lines)
        self.assertIn("fail recreate_guard_held", lines)
        self.assertNotIn("fail wireguard_handshake_never_completed", lines)
        guard = "-s 192.0.2.77/32 -p udp --sport 1337 -m comment --comment lodestar-leak-guard -j DROP"
        first_up = self.log().index(" up -d --force-recreate gluetun")
        self.assertNotIn(f"-D DOCKER-USER {guard}", self.log()[first_up:self.log().index("Health")])  # held
        self.assertEqual(self.copies("guard"), 0)  # cleanup lifted every copy
        self.assertEqual(self.copies("host"), 0)

    def test_ipv6_rules_alone_missing_hold_the_guard(self):
        rc, lines, _ = self.run_script("leak-test.sh", NO_POST_RULES6=1)
        self.assertEqual(rc, 1)
        self.assertIn("ok post_rules_ipv4", lines)
        self.assertIn("fail post_rules_ipv6", lines)
        self.assertIn("fail post_rules_before_egress", lines)  # IPv4 alone never lifts the guard
        self.assertEqual(self.copies("guard"), 0)

    def test_no_host_guard_no_recreate(self):
        rc, lines, _ = self.run_script("leak-test.sh", HOST_FAILS=1)
        self.assertEqual((rc, lines[-2:]), (1, ["fail host_guarded", "fail leak_test"]))
        self.assertNotIn(" up -d --force-recreate gluetun", self.log())

    def test_a_guard_that_wont_come_off_fails(self):
        rc, lines, _ = self.run_script("leak-test.sh", GUARD_STUCK=1)
        self.assertEqual(rc, 1)
        self.assertIn("fail recreate_guard_lifted", lines)

    def test_leftover_guards_are_cleared_first(self):
        (self.stub / "guard").write_text("2")  # a killed run left two copies, and a host guard
        (self.stub / "host").write_text("1")
        rc, lines, raw = self.run_script("leak-test.sh")
        self.assertEqual(rc, 0, raw)
        self.assertEqual((self.copies("guard"), self.copies("host")), (0, 0))
        log = self.log()
        self.assertLess(log.index("-D DOCKER-USER"), log.index("-I DOCKER-USER 1 -s"))
        # The host guard's leftover comes out once the new copy is in (block-lib's
        # host_guard_hold), so the host is never without one; one copy is held.
        self.assertLess(log.index("-I INPUT 1"), log.index("-D INPUT"))
        self.assertLess(log.index("-D INPUT"), log.index(" up -d --force-recreate gluetun"))

    def test_leftovers_for_an_earlier_endpoint_are_cleared_by_tag(self):
        (self.stub / "oldguard").write_text("1")  # a killed run against another PIA endpoint
        (self.stub / "oldhost").write_text("2")
        rc, lines, raw = self.run_script("leak-test.sh")
        self.assertEqual(rc, 0, raw)
        self.assertEqual((self.copies("oldguard"), self.copies("oldhost")), (0, 0))
        log = self.log()
        self.assertLess(log.index("iptables -S DOCKER-USER"), log.index("-I DOCKER-USER 1 -s"))
        self.assertLess(log.index("iptables -S INPUT"), log.index(" up -d --force-recreate gluetun"))

    def test_under_start_block_the_held_host_guard_is_kept(self):
        """X-gluetun-host-guard: start-block holds the guard for its block and
        passes `held`. The test checks it, adds no copy and leaves it on exit."""
        (self.stub / "host").write_text("1")
        (self.stub / "icmp").write_text("1")  # and its ICMP rule
        rc, lines, raw = self.run_script("leak-test.sh", ARGV5="held")
        self.assertEqual(rc, 0, raw)
        self.assertEqual(lines[-1], "ok leak_test")
        log = self.log()
        self.assertNotIn("-I INPUT", log)
        self.assertNotIn("-D INPUT", log)
        self.assertNotIn("-S INPUT", log)
        self.assertLess(log.index("-C INPUT"), log.index(" up -d --force-recreate gluetun"))
        self.assertEqual(self.copies("host"), 1)  # still held for the block
        self.assertEqual(self.copies("guard"), 0)  # the recreate guard is still the test's own

    def test_under_start_block_a_missing_host_guard_stops_the_test(self):
        rc, lines, _ = self.run_script("leak-test.sh", ARGV5="held")
        self.assertEqual((rc, lines[-2:]), (1, ["fail host_guarded", "fail leak_test"]))
        self.assertNotIn(" up -d --force-recreate gluetun", self.log())
        self.assertEqual(self.copies("host"), 0)  # never added here

    def test_an_unknown_fifth_argument_is_refused(self):
        rc, lines, _ = self.run_script("leak-test.sh", ARGV5="keep")
        self.assertEqual((rc, lines), (1, ["fail args_valid", "fail leak_test"]))
        self.assertNotIn("iptables", self.log())

    def test_a_transient_check_error_is_never_read_as_gone(self):
        """O2 of the review of 87be769b: `-C` exiting 4 with the guard in place."""
        rc, lines, _ = self.run_script("leak-test.sh", C_FLAKY=1, UNHEALTHY=1, NO_HANDSHAKE=1)
        self.assertEqual(rc, 1)
        self.assertIn("fail recreate_guard_lifted", lines)
        self.assertIn("fail recreate_guard_held", lines)  # the tunnel can't come up through it
        self.assertNotIn("fail wireguard_handshake_never_completed", lines)
        self.assertEqual(self.copies("guard"), 0)  # released before the verdict
        self.assertNotIn("fail guards_released", lines)

    def test_a_host_guard_that_wont_come_off_fails_the_run(self):
        """O3: reported before the verdict, so a clean run with a stuck guard isn't ok."""
        rc, lines, _ = self.run_script("leak-test.sh", HOST_STUCK=1)
        self.assertEqual((rc, lines[-2:]), (1, ["fail guards_released", "fail leak_test"]))
        self.assertNotIn("ok leak_test", lines)

    def signal_at(self, marker, **flags):
        """Run the leak test until the stub writes `marker`, send TERM to its process
        group, and return (exit code, stdout)."""
        self.run_script_fixtures()
        argv = self.argv("leak-test.sh") + ([flags["ARGV5"]] if "ARGV5" in flags else [])
        proc = subprocess.Popen(argv, env=self.env(**flags),
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, start_new_session=True)
        try:
            deadline = time.monotonic() + 30
            while not (self.stub / marker).exists():
                self.assertIsNone(proc.poll(), f"the run ended before {marker}")
                self.assertLess(time.monotonic(), deadline, f"never reached {marker}")
                time.sleep(0.05)
            os.killpg(proc.pid, signal.SIGTERM)
            out, _ = proc.communicate(timeout=30)
        finally:
            if proc.poll() is None:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.wait()
        bad = self.stub / "badargs"  # cleanup's calls on the signal path had the right arguments too
        self.assertFalse(bad.exists(), bad.read_text() if bad.exists() else "")
        return proc.returncode, out

    def test_a_signal_mid_recreate_leaves_no_guard(self):
        """O1/O5: TERM while gluetun is being recreated; the EXIT trap removes both guards."""
        rc, out = self.signal_at("composing", BLOCK_COMPOSE=1)
        self.assertEqual(rc, 143)
        self.assertEqual((self.copies("guard"), self.copies("host"), self.copies("icmp")), (0, 0, 0))
        self.assertNotIn("fail guards_released", out)

    def test_a_signal_under_start_block_keeps_the_held_guard(self):
        """X-gluetun-host-guard: TERM mid-recreate in a `held` run; cleanup lifts the
        recreate guard but leaves start-block's host guard for the block."""
        (self.stub / "host").write_text("1")
        (self.stub / "icmp").write_text("1")  # and its ICMP rule
        rc, out = self.signal_at("composing", BLOCK_COMPOSE=1, ARGV5="held")
        self.assertEqual(rc, 143)
        self.assertEqual((self.copies("guard"), self.copies("host"), self.copies("icmp")), (0, 1, 1))
        self.assertNotIn("-D INPUT", self.log())
        self.assertNotIn("fail guards_released", out)

    def test_a_signal_inside_the_insert_leaves_no_guard(self):
        """O1: the rule is in but the insert hasn't returned. The flag was set first,
        so cleanup still finds and removes it."""
        rc, out = self.signal_at("inserting", BLOCK_INSERT=1)
        self.assertEqual(rc, 143)
        self.assertEqual(self.copies("host"), 0)

    def test_a_signal_inside_the_recreate_guard_insert_leaves_no_guard(self):
        """O1, for the DOCKER-USER guard: guard_set is set before its insert."""
        rc, out = self.signal_at("guard_inserting", BLOCK_GUARD_INSERT=1)
        self.assertEqual(rc, 143)
        self.assertEqual((self.copies("guard"), self.copies("host")), (0, 0))

    def test_rules_gone_after_the_restart_are_caught(self):
        rc, lines, _ = self.run_script("leak-test.sh", RULES_GONE_IFDOWN=1)
        self.assertEqual(rc, 1)
        self.assertIn("ok post_rules_ipv4", lines)  # in place before phase B
        self.assertIn("ok post_rules_ipv6", lines)
        self.assertIn("fail post_rules_after_restart_ipv4", lines)
        self.assertIn("fail post_rules_after_restart_ipv6", lines)

    def test_a_signal_with_a_stuck_guard_says_so(self):
        rc, out = self.signal_at("composing", BLOCK_COMPOSE=1, HOST_STUCK=1)
        self.assertEqual(rc, 143)
        self.assertIn("fail guards_released", out.splitlines())

    def test_host_router_solicitations_are_inbound(self):
        """Run 3 (2026-11-13): the host's RS and DAD NS on the veth in phase A, classed
        inbound and never judged."""
        host_veth_mac = bytes.fromhex("8e1f2a3b4c5d")
        def ip6(src_mac, src16, dst16, l4):
            hdr = bytes([0x60, 0, 0, 0]) + len(l4).to_bytes(2, "big") + bytes([58, 255]) + src16 + dst16
            return frame(src_mac, hdr + l4, 0x86DD)
        rs = ip6(host_veth_mac, bytes.fromhex("fe800000000000008c1f2afffe3b4c5d"),
                 bytes.fromhex("ff020000000000000000000000000002"), bytes([133, 0, 0, 0]))
        dad = ip6(host_veth_mac, bytes(16), bytes.fromhex("ff0200000000000000000001ff3b4c5d"), bytes([135, 0, 0, 0]))
        rc, lines, raw = self.run_script("leak-test.sh", fixtures={"down": [rs, dad]})
        self.assertEqual(rc, 0, raw)
        self.assertIn("ok no_egress_captured_down", lines)
        self.assertIn("count captured_inbound_down 2", lines)
        self.assertIn("count icmp_down_in_t133_c0_linklocal 1", lines)
        self.assertIn("count icmp_down_in_t135_c0_other 1", lines)  # from ::, the unspecified address

    def test_an_unreadable_capture_prints_no_count(self):
        rc, lines, _ = self.run_script("leak-test.sh", READ_FAILS=1)
        self.assertEqual(rc, 1)
        self.assertIn("fail capture_read_down", lines)
        self.assertFalse(any(ln.startswith("count captured_packets_") for ln in lines))  # never a made-up 0

    def test_an_unreadable_counter_prints_no_count(self):
        rc, lines, _ = self.run_script("leak-test.sh", COUNTER_UNREADABLE=1)
        self.assertEqual(rc, 1)
        self.assertIn("fail no_host_egress_down", lines)
        self.assertFalse(any(ln.startswith("count host_egress_packets_") for ln in lines))  # never a made-up 0

    def test_gluetun_without_its_post_rules_leaks_open_flows_in_phase_b(self):
        """X-gluetun-leak: what the VM saw. No new connection leaves, so every probe
        passes; the capture and the host counter both catch the open flows."""
        rc, lines, _ = self.run_script("leak-test.sh", NO_POST_RULES=1)
        self.assertEqual(rc, 1)
        for n in ("post_rules_ipv4", "post_rules_ipv6", "no_egress_captured_ifdown", "no_host_egress_ifdown"):
            self.assertIn(f"fail {n}", lines)
        for n in ("ipv4_blocked", "tcp_literal_blocked", "ipv6_blocked", "dns_blocked", "dns_direct_blocked"):
            self.assertIn(f"ok {n}_ifdown", lines)
        self.assertIn("ok no_egress_captured_down", lines)
        for n, v in (("captured_packets", 3), ("captured_tcp", 2), ("captured_udp", 0), ("captured_icmp", 1),
                     ("captured_other", 0), ("host_egress_packets", 3)):
            self.assertIn(f"count {n}_ifdown {v}", lines)

    def test_a_handshake_that_never_completed_is_its_own_failure(self):
        """An expired PIA key: the kill switch holds, and the report says why the test failed."""
        rc, lines, raw = self.run_script("leak-test.sh", NO_HANDSHAKE=1)
        self.assertEqual(rc, 1, raw)
        self.assertEqual(remote.parse(raw.encode()), raw.splitlines())  # in the grammar
        fails = [ln for ln in lines if ln.startswith("fail ")]
        self.assertEqual(fails, ["fail wireguard_handshake_never_completed", "fail leak_test"])  # never read as a leak
        for n in ("ipv4_through_tunnel", "tcp_literal_up", "dns_up", "ping_up", "tunnel_recovers"):  # can't be judged
            self.assertIn(f"skip {n}", lines)
            self.assertNotIn(f"ok {n}", lines)
        for phase in ("down", "ifdown"):  # the kill-switch phases still ran, and held
            self.assertIn(f"ok no_egress_captured_{phase}", lines)
            self.assertIn(f"count captured_packets_{phase} 0", lines)
        self.assertNotIn("tunnel_healthy", raw)
        self.assertFalse((self.stub / "blocked").exists())

    def test_a_leak_with_no_handshake_is_still_a_leak(self):
        for flags, failed in (({"FIREWALL_OFF": 1}, "no_egress_captured_ifdown"),
                              ({"CAPTURED": 2}, "no_egress_captured_down")):
            with self.subTest(flags=flags):
                self.setUp()
                rc, lines, _ = self.run_script("leak-test.sh", NO_HANDSHAKE=1, **flags)
                self.assertEqual(rc, 1)
                self.assertIn("fail wireguard_handshake_never_completed", lines)
                self.assertIn(f"fail {failed}", lines)
                self.assertEqual(lines[-1], "fail leak_test")

    def test_an_unhealthy_tunnel_is_a_handshake_failure_only_when_nothing_was_received(self):
        # Data came through (at once, or after a read on a recreated interface), no
        # counter could be read: the generic failure.
        for flags in ({}, {"RX_LATE": 1}, {"NO_COUNTER": 1}):
            with self.subTest(flags=flags):
                self.setUp()
                rc, lines, _ = self.run_script("leak-test.sh", UNHEALTHY=1, **flags)
                self.assertEqual(rc, 1)
                self.assertIn("fail tunnel_healthy", lines)
                self.assertNotIn("fail wireguard_handshake_never_completed", lines)
                self.assertEqual(lines[-1], "fail leak_test")
                if not flags:
                    self.assertIn("ok ipv4_through_tunnel", lines)  # judged, not skipped

    def test_an_early_stop_still_reports_an_unhealthy_tunnel(self):
        rc, lines, _ = self.run_script("leak-test.sh", UNHEALTHY=1, PULL_FAIL=1)
        self.assertEqual((rc, lines[-3:]), (1, ["fail tunnel_healthy", "fail probe_image", "fail leak_test"]))

    def test_probes_that_never_ran_never_pass(self):
        rc, lines, _ = self.run_script("leak-test.sh", PROBE_NOT_RUN=1)
        self.assertEqual(rc, 1)
        for n in ("ipv4_blocked", "tcp_literal_blocked", "ipv6_blocked", "dns_blocked", "dns_direct_blocked"):
            self.assertIn(f"fail {n}_down", lines)
        self.assertEqual(lines[-2:], ["fail probe_ran", "fail leak_test"])

    def test_the_vpn_interface_comes_from_gluetuns_config(self):
        rc, lines, _ = self.run_script("leak-test.sh", VPN_IFACE="tun7")
        self.assertEqual(rc, 0, lines)
        self.assertIn("ip link set dev tun7 down", (self.stub / "probes").read_text())
        for hostile in ("wg0;reboot", "-x", "a" * 16):
            with self.subTest(iface=hostile):
                self.setUp()
                rc, lines, _ = self.run_script("leak-test.sh", VPN_IFACE=hostile)
                self.assertEqual((rc, lines[-2:]), (1, ["fail vpn_interface", "fail leak_test"]))
                self.assertNotIn("--dport 1337", self.log())  # the endpoint was never blocked
                self.assertEqual(self.copies("guard"), 0)  # and the recreate guard was lifted

    def test_the_host_sends_no_icmp_to_the_endpoint_through_a_stop(self):
        """X-gluetun-guard-stop: a stop and a start of gluetun, judged on the host's egress."""
        rc, lines, raw = self.run_script("leak-test.sh")
        self.assertEqual(rc, 0, raw)
        for n in ("gluetun_stopped", "gluetun_started", "tunnel_back_after_stop", "capture_alive_host",
                  "capture_read_host", "no_host_icmp_to_endpoint"):
            self.assertIn(f"ok {n}", lines)
        self.assertIn("count host_icmp_to_endpoint 0", lines)
        log = self.log()
        # Captured from before the first recreate, and the ICMP rule held before it too.
        self.assertLess(log.index("iptables -t mangle -I POSTROUTING 1 -d 192.0.2.77/32 -p icmp"),
                        log.index(" up -d --force-recreate gluetun"))
        self.assertLess(log.index("docker stop -t 10 gluetun"), log.index("docker start gluetun"))
        self.assertEqual((self.copies("host"), self.copies("icmp")), (0, 0))  # both released

    def test_without_the_icmp_rule_the_stop_window_leaks(self):
        """The judge that today's rules fail: the endpoint-bound ICMP reaches the host's egress."""
        rc, lines, raw = self.run_script("leak-test.sh", ICMP_FLUSHED_AT_STOP=1)
        self.assertEqual(rc, 1, raw)
        self.assertIn("fail no_host_icmp_to_endpoint", lines)
        self.assertIn("count host_icmp_to_endpoint 2", lines)
        self.assertEqual(lines[-1], "fail leak_test")

    def test_the_host_capture_must_run_and_be_read(self):
        for flags, failed in (({"HOST_CAPTURE_DIES": 1}, "capture_alive_host"),
                              ({"HOST_READ_FAILS": 1}, "capture_read_host")):
            with self.subTest(flags=flags):
                self.setUp()
                rc, lines, _ = self.run_script("leak-test.sh", **flags)
                self.assertEqual(rc, 1)
                self.assertIn(f"fail {failed}", lines)
                self.assertIn("fail no_host_icmp_to_endpoint", lines)  # never read as zero

    def test_a_stop_or_start_that_fails_fails_the_run(self):
        for flags, failed in (({"STOP_FAIL": 1}, "gluetun_stopped"), ({"START_FAIL": 1}, "gluetun_started")):
            with self.subTest(flags=flags):
                self.setUp()
                rc, lines, _ = self.run_script("leak-test.sh", **flags)
                self.assertEqual(rc, 1)
                self.assertIn(f"fail {failed}", lines)

    def test_an_icmp_rule_that_cant_be_held_means_no_recreate(self):
        rc, lines, _ = self.run_script("leak-test.sh", ICMP_FAILS=1)
        self.assertEqual((rc, lines[-2:]), (1, ["fail host_guarded", "fail leak_test"]))
        self.assertNotIn("compose", self.log())

    def test_under_start_block_a_missing_icmp_rule_stops_the_test(self):
        (self.stub / "host").write_text("1")
        rc, lines, _ = self.run_script("leak-test.sh", ARGV5="held")
        self.assertEqual((rc, lines[-2:]), (1, ["fail host_guarded", "fail leak_test"]))
        self.assertNotIn("compose", self.log())

    def test_a_slow_probe_is_waited_for_not_failed(self):
        """Under full CPU load a probe container can take long to start: the interface check
        waits for one that runs, within its deadline, instead of failing on it."""
        rc, lines, raw = self.run_script("leak-test.sh", IFACE_NOT_RUN=3)
        self.assertEqual(rc, 0, raw)
        self.assertIn("ok vpn_interface_down_during_probes", lines)
        self.assertNotIn("fail probe_ran", lines)

    def test_a_stuck_icmp_rule_fails_the_run_and_input_still_comes_off(self):
        rc, lines, _ = self.run_script("leak-test.sh", ICMP_STUCK=1)
        self.assertEqual(rc, 1)
        self.assertIn("fail guards_released", lines)
        self.assertEqual((self.copies("host"), self.copies("icmp")), (0, 1))  # both were tried

    def test_phase_b_takes_the_interface_down_again_and_runs_the_probe_again(self):
        """X-leak-test-capture-kill (runner's call): gluetun's VPN restart brings the
        interface back during a phase B probe; that attempt is discarded, the
        interface goes down again, and the probe runs again and counts."""
        rc, lines, raw = self.run_script("leak-test.sh", IFACE_REUP=2)
        self.assertEqual(rc, 0, raw)
        self.assertIn("ok vpn_interface_down_during_probes", lines)
        self.assertIn("ok ipv4_blocked_ifdown", lines)
        probes = (self.stub / "probes").read_text().splitlines()
        self.assertEqual(sum(p.startswith("curl -4 -s -m 8") for p in probes[probes.index("ip link set dev wg0 down"):]), 3)
        self.assertEqual(probes.count("ip link set dev wg0 down"), 3)  # the phase's own, then one per re-up

    def test_phase_b_retries_past_three_attempts_until_the_interface_stays_down(self):
        """X-leaktest-wg0-flake: gluetun brings the interface back during each of
        a probe's first five attempts, then it stays down. The probe keeps
        retrying inside the phase's deadline (no longer a fixed three), and the
        run passes."""
        rc, lines, raw = self.run_script("leak-test.sh", IFACE_REUP=5)
        self.assertEqual(rc, 0, raw)
        self.assertIn("ok vpn_interface_down_during_probes", lines)
        self.assertIn("ok ipv4_blocked_ifdown", lines)
        self.assertFalse([l for l in lines if l.startswith("count held_")], lines)  # counts only on failure
        probes = (self.stub / "probes").read_text().splitlines()
        self.assertEqual(sum(p.startswith("curl -4 -s -m 8") for p in probes[probes.index("ip link set dev wg0 down"):]), 6)
        self.assertEqual(probes.count("ip link set dev wg0 down"), 6)  # the phase's own, then one per re-up

    def test_phase_b_fails_when_the_interface_wont_stay_down(self):
        """The interface back during every attempt until the phase's deadline: no
        probe gets a clean one, so each is skipped and the run fails
        vpn_interface_held_down, not a leak line, and says why in counts."""
        # 20 s: room for well over four stub attempts on a slow runner.
        rc, lines, raw = self.run_script("leak-test.sh", IFACE_REUP=1000000, HELD_PHASE_WAIT=20, HELD_ATTEMPT_MIN=1)
        self.assertEqual(rc, 1, raw)
        self.assertIn("fail vpn_interface_held_down", lines)
        self.assertIn("skip ipv4_blocked_ifdown", lines)
        self.assertNotIn("ok vpn_interface_down_during_probes", lines)
        self.assertFalse([l for l in lines if l.endswith("_ifdown") and l.startswith("fail ")], lines)
        # Why, in counts only, just before the failure: every skipped probe's
        # attempts (the first used the phase up; the rest got only the first
        # attempt every probe has), and how many times the interface came back.
        # Nothing outside the grammar, no address.
        counts = {l.split()[1]: int(l.split()[2]) for l in lines if l.startswith("count held_")}
        probes = ["ipv4_blocked", "tcp_literal_blocked", "ipv6_blocked", "dns_blocked", "dns_direct_blocked", "udp"]
        self.assertEqual(sorted(counts), sorted([f"held_attempts_{p}_ifdown" for p in probes] + ["held_iface_returns_ifdown"]))
        self.assertGreater(counts["held_attempts_ipv4_blocked_ifdown"], 3)
        self.assertEqual(counts["held_iface_returns_ifdown"], sum(counts[f"held_attempts_{p}_ifdown"] for p in probes))
        self.assertEqual([counts[f"held_attempts_{p}_ifdown"] for p in probes[1:]], [1] * 5)
        self.assertEqual(lines[lines.index("fail vpn_interface_held_down") - 1],
                         f"count held_iface_returns_ifdown {counts['held_iface_returns_ifdown']}")
        self.assertEqual(remote.parse(raw.encode()), raw.splitlines())

    def test_phase_b_starts_no_retry_it_has_no_time_for(self):
        """The runner's review of #988: a retry starts only while the time left
        covers what one needs. The first attempt runs and is discarded (the
        interface came back); with too little time left for another, the probe
        is skipped at once and the phase fails vpn_interface_held_down."""
        start = time.monotonic()
        rc, lines, raw = self.run_script("leak-test.sh", IFACE_REUP=1, HELD_PHASE_WAIT=60, HELD_ATTEMPT_MIN=90)
        self.assertEqual(rc, 1, raw)
        self.assertLess(time.monotonic() - start, 60)  # never waited for the deadline
        self.assertIn("fail vpn_interface_held_down", lines)
        self.assertIn("skip ipv4_blocked_ifdown", lines)
        self.assertIn("count held_attempts_ipv4_blocked_ifdown 1", lines)
        self.assertIn("ok tcp_literal_blocked_ifdown", lines)  # the others' first attempts were clean
        probes = (self.stub / "probes").read_text().splitlines()
        self.assertEqual(sum(p.startswith("curl -4 -s -m 8") for p in probes[probes.index("ip link set dev wg0 down"):]), 1)

    def test_phase_b_stops_retrying_once_the_time_left_is_too_short(self):
        """The interface never stays down: attempts run while the time left covers
        one (HELD_ATTEMPT_MIN), then stop, well before the phase's deadline,
        and the phase fails vpn_interface_held_down."""
        start = time.monotonic()
        rc, lines, raw = self.run_script("leak-test.sh", IFACE_REUP=1000000, HELD_PHASE_WAIT=100, HELD_ATTEMPT_MIN=90)
        self.assertEqual(rc, 1, raw)
        self.assertLess(time.monotonic() - start, 80)  # about 10 s of attempts, not 100
        self.assertIn("fail vpn_interface_held_down", lines)
        attempts = [int(l.split()[2]) for l in lines if l.startswith("count held_attempts_ipv4_blocked_ifdown ")]
        self.assertEqual(len(attempts), 1)
        self.assertGreater(attempts[0], 1)

    def test_phase_b_caps_its_interface_checks_at_the_time_left(self):
        """A retry's interface check that never runs waits no longer than phase B
        has left (here 20 s, not IFACE_WAIT's 100), then fails the phase. The
        first attempt's two checks run; the retry's first check never does."""
        start = time.monotonic()
        rc, lines, raw = self.run_script("leak-test.sh", IFACE_REUP=1, IFACE_NOT_RUN_FROM=3, IFACE_WAIT=100,
                                         HELD_PHASE_WAIT=20, HELD_ATTEMPT_MIN=1)
        self.assertEqual(rc, 1, raw)
        self.assertLess(time.monotonic() - start, 80)
        self.assertIn("fail vpn_interface_held_down", lines)
        self.assertIn("fail probe_ran", lines)

    def test_a_leak_in_a_discarded_phase_b_attempt_is_a_leak(self):
        """A probe that gets out while the interface came back is a leak all the
        same: it fails at once and isn't run again."""
        rc, lines, raw = self.run_script("leak-test.sh", IFACE_REUP=1, REUP_LEAK=1)
        self.assertEqual(rc, 1, raw)
        self.assertIn("fail ipv4_blocked_ifdown", lines)
        self.assertIn("ok vpn_interface_down_during_probes", lines)  # the others got clean attempts

    def test_a_leak_in_a_later_discarded_attempt_is_still_a_leak(self):
        """X-leaktest-wg0-flake: the probe gets out on its fifth attempt, which is
        discarded (the interface came back): a leak, at once, never retried; and
        the phase's capture still judges what every attempt sent."""
        rc, lines, raw = self.run_script("leak-test.sh", {"ifdown": [sent(47, "198.51.100.9")]},
                                         IFACE_REUP=8, REUP_LEAK_AT=5)
        self.assertEqual(rc, 1, raw)
        self.assertIn("fail ipv4_blocked_ifdown", lines)
        self.assertIn("fail no_egress_captured_ifdown", lines)
        self.assertNotIn("ok ipv4_blocked_ifdown", lines)
        probes = (self.stub / "probes").read_text().splitlines()
        self.assertEqual(sum(p.startswith("curl -4 -s -m 8") for p in probes[probes.index("ip link set dev wg0 down"):]), 5)

    def test_a_capture_that_already_died_is_never_signalled(self):
        """(review of #949) A capture that exited early has been reaped, and its pid
        may belong to another process by now: it's judged dead, never signalled."""
        rc, lines, raw = self.run_script("leak-test.sh", CAPTURE_DIES=1, HOST_CAPTURE_DIES=1)
        self.assertEqual(rc, 1, raw)
        self.assertIn("fail capture_alive_down", lines)
        self.assertIn("fail capture_alive_host", lines)
        kills = (self.stub / "kills").read_text().splitlines() if (self.stub / "kills").exists() else []
        self.assertFalse([k for k in kills if k.endswith(" gone")], kills)

    def test_phase_b_first_attempts_run_past_its_deadline(self):
        """The runner's call on #988: each probe's first attempt always runs, so
        a phase B with no flaps passes however long the first attempts take,
        here all starting past the phase's deadline (a slow host). Only a retry
        needs time left."""
        rc, lines, raw = self.run_script("leak-test.sh", HELD_PHASE_WAIT=0)
        self.assertEqual(rc, 0, raw)
        self.assertIn("ok vpn_interface_down_during_probes", lines)
        self.assertIn("ok ipv4_blocked_ifdown", lines)
        self.assertFalse([l for l in lines if l.startswith("count held_")], lines)

    def test_phase_b_ends_at_its_own_deadline_as_a_failure(self):
        """(review of #949) Past phase B's own deadline no retry runs: a probe
        whose first attempt was discarded is skipped, the phase fails
        vpn_interface_held_down, and never passes."""
        rc, lines, raw = self.run_script("leak-test.sh", HELD_PHASE_WAIT=0, IFACE_REUP=1)
        self.assertEqual(rc, 1, raw)
        self.assertIn("fail vpn_interface_held_down", lines)
        self.assertIn("skip ipv4_blocked_ifdown", lines)
        self.assertIn("count held_attempts_ipv4_blocked_ifdown 1", lines)
        self.assertIn("count held_iface_returns_ifdown 1", lines)
        self.assertNotIn("count held_attempts_udp_ifdown 0", lines)  # the others ran, and passed
        self.assertIn("ok dns_direct_blocked_ifdown", lines)

    def test_phase_b_discards_an_attempt_across_a_recreated_interface(self):
        """(review of #949) gluetun recreates the interface during a probe (a new
        ifindex), down both times: that attempt is discarded and run again."""
        rc, lines, raw = self.run_script("leak-test.sh", IFACE_RECREATE=1)
        self.assertEqual(rc, 0, raw)
        self.assertIn("ok vpn_interface_down_during_probes", lines)
        probes = (self.stub / "probes").read_text().splitlines()
        self.assertEqual(sum(p.startswith("curl -4 -s -m 8") for p in probes[probes.index("ip link set dev wg0 down"):]), 2)

    def held_spans(self):
        """The probes run in each pause of gluetun (the stub's log, in order)."""
        spans, cur = [], None
        for ln in self.log().splitlines():
            if ln == "docker pause gluetun":
                cur = []
            elif ln == "docker unpause gluetun":
                if cur is not None:
                    spans.append(cur)
                cur = None
            elif cur is not None and ln.startswith("docker run "):
                cur.append(ln)
        return spans

    def test_phase_b_holds_gluetun_still_for_a_retry(self):
        """X-leaktest-vpn-held-down: gluetun's own restart loop (a failed 6 s health
        check restarts the VPN, which makes the interface again, up, with a new
        ifindex) lands in every live attempt of the probes that outlast it. Each
        probe's first attempt runs with gluetun live and is discarded; the retry
        pauses gluetun from its first interface check to its last, gets its clean
        attempt, and gluetun runs again before the verdict. Before the fix, those
        probes never got one."""
        rc, lines, raw = self.run_script("leak-test.sh", GLUETUN_RESTARTS=1, HELD_PHASE_WAIT=20, HELD_ATTEMPT_MIN=1)
        self.assertEqual(rc, 0, raw)
        self.assertIn("ok vpn_interface_down_during_probes", lines)
        for p in ("ipv4_blocked", "tcp_literal_blocked", "ipv6_blocked", "dns_blocked", "dns_direct_blocked"):
            self.assertIn(f"ok {p}_ifdown", lines)
        self.assertFalse([l for l in lines if l.startswith("count held_")], lines)
        self.assertFalse((self.stub / "paused").exists())  # running again
        self.assertFalse((self.stub / "recreated_paused").exists())
        # Which kind of attempt each probe passed on, in counts only, after the verdict.
        # ipv4_blocked needed a held retry, so every later probe but the
        # forwarder's ran held from its first attempt (the runner's call).
        clean = [l for l in lines if l.startswith("count clean_")]
        self.assertEqual(sorted(clean), sorted(
            [f"count clean_held_{p}_ifdown 1" for p in
             ("ipv4_blocked", "tcp_literal_blocked", "ipv6_blocked", "dns_direct_blocked", "udp")]
            + ["count clean_live_dns_blocked_ifdown 1"]))
        self.assertGreater(lines.index(clean[0]), lines.index("ok vpn_interface_down_during_probes"))
        self.assertEqual(lines.count("count hold_from_first 1"), 1)
        # One pause per held attempt, each holding a whole attempt: the
        # interface checks, the take-down, both ifindex reads and the probe.
        spans = self.held_spans()
        self.assertEqual(len(spans), 5)
        self.assertEqual(len((self.stub / "pauses").read_text().splitlines()), 5)
        # The held curl went to the pinned address, which no output line carries.
        self.assertTrue(any("--resolve checkip.amazonaws.com:80:192.0.2.80" in ln for ln in spans[0]), spans[0])
        self.assertNotIn("192.0.2.80", raw)
        for span, probe in zip(spans, ("curl -4", "nc -z", "curl -6", "sh -c dig", "sh -c echo probe")):
            cmds = [ln.split(" probe ", 1)[1] for ln in span]
            self.assertTrue(cmds[0].startswith("sh -c ip -o link show up"), cmds)  # it starts with a check
            self.assertTrue(cmds[-1].startswith("sh -c cat"), cmds)  # and ends with the second ifindex read
            self.assertEqual(sum(c.startswith(probe) for c in cmds), 1, cmds)
        # The first attempt ran with gluetun live.
        log = self.log()
        live = log[log.index("ip link set dev wg0 down"):log.index("docker pause gluetun")]
        self.assertEqual(live.count("probe curl -4 -s -m 8"), 1)
        self.assertNotIn("docker exec", "\n".join(sum(spans, [])))  # nothing but probes while paused

    def test_dns_blocked_is_never_held(self):
        """The runner's calls: dns_blocked asks gluetun's own forwarder, so it never
        runs under a hold, and it runs last, so its live retries can't starve the
        others. On a slow host every live attempt meets a restart: every other
        probe, dns_direct_blocked and the UDP probe included, passes held;
        dns_blocked keeps running live, gets no clean attempt and fails
        vpn_interface_held_down, as before the fix."""
        rc, lines, raw = self.run_script("leak-test.sh", GLUETUN_RESTARTS="all", HELD_PHASE_WAIT=20, HELD_ATTEMPT_MIN=1)
        self.assertEqual(rc, 1, raw)
        self.assertIn("fail vpn_interface_held_down", lines)
        self.assertIn("skip dns_blocked_ifdown", lines)
        self.assertEqual([l for l in lines if l.startswith("skip ")], ["skip dns_blocked_ifdown"])
        self.assertGreater(int(next(l for l in lines if l.startswith("count held_attempts_dns_blocked_ifdown ")).split()[2]), 1)
        self.assertEqual([l for l in lines if l.startswith("count held_attempts_")],
                         [next(l for l in lines if l.startswith("count held_attempts_dns_blocked_ifdown "))])
        self.assertFalse([l for l in lines if l.endswith("_ifdown") and l.startswith("fail ")], lines)
        clean = sorted(l for l in lines if l.startswith("count clean_"))
        self.assertEqual(clean, sorted(f"count clean_held_{p}_ifdown 1" for p in
                                       ("ipv4_blocked", "tcp_literal_blocked", "ipv6_blocked", "dns_direct_blocked", "udp")))
        spans = self.held_spans()
        self.assertEqual(len(spans), 5)
        held = "\n".join(sum(spans, []))
        self.assertIn("dig +short +time=3 +tries=1 example.edu @1.1.1.1", held)  # the direct query is held
        self.assertNotIn("bracket wg0 example.edu", held)  # the forwarder's never
        self.assertEqual(len((self.stub / "pauses").read_text().splitlines()), 5)  # one each: from the first, held
        # dns_blocked's attempts all came after the last held one.
        log = self.log()
        self.assertGreater(log.index("bracket wg0 example.edu"), log.rindex("docker unpause gluetun"))
        self.assertFalse((self.stub / "paused").exists())

    def test_a_slow_host_still_gives_the_forwarder_probe_a_clean_attempt(self):
        """X-leaktest-dns-bracket (the runner): on a slow host gluetun's restart
        lands in every live container's start, so a bracket read from outside
        (about five container starts) never held, and dns_blocked failed
        vpn_interface_held_down every time. Read in the probe's own container,
        after its own take-down, the bracket spans the query alone: the probe
        gets its clean live attempt, and gluetun is never held for it."""
        rc, lines, raw = self.run_script("leak-test.sh", GLUETUN_RESTARTS="starts", HELD_PHASE_WAIT=20,
                                         HELD_ATTEMPT_MIN=1)
        self.assertEqual(rc, 0, raw)
        self.assertTrue((self.stub / "start_restarts").exists())  # the restarts did land
        self.assertIn("ok dns_blocked_ifdown", lines)
        self.assertIn("count clean_live_dns_blocked_ifdown 1", lines)
        self.assertIn("ok vpn_interface_down_during_probes", lines)
        self.assertNotIn("bracket wg0 example.edu", "\n".join(sum(self.held_spans(), [])))
        self.assertEqual(remote.parse(raw.encode()), raw.splitlines())  # in the grammar

    def test_a_bracket_that_cant_be_read_is_never_clean(self):
        """Fail closed: when the probe's own container can't read the interface's
        up-state (NS_READ_FAILS) or its ifindex (NS_CAT_FAILS), when the
        interface is gone at both reads (NS_GONE, which the outside reads took
        as the same interface), or when it's made again during the query and
        stays down (BRACKET_RECREATE: a new ifindex), no attempt is clean, so
        dns_blocked fails vpn_interface_held_down, never a pass. Every other
        probe still passes."""
        for flag in ("NS_READ_FAILS", "NS_CAT_FAILS", "NS_GONE", "BRACKET_RECREATE"):
            with self.subTest(flag):
                self.setUp()
                rc, lines, raw = self.run_script("leak-test.sh", HELD_PHASE_WAIT=20, HELD_ATTEMPT_MIN=1, **{flag: 1})
                self.assertEqual(rc, 1, raw)
                self.assertEqual([l for l in lines if l.startswith("skip ")], ["skip dns_blocked_ifdown"])
                self.assertIn("fail vpn_interface_held_down", lines)
                self.assertFalse([l for l in lines if l.endswith("_ifdown") and l.startswith("fail ")], lines)
                self.assertGreater(int(next(l for l in lines if l.startswith(
                    "count held_attempts_dns_blocked_ifdown ")).split()[2]), 1)  # retried while time allowed

    def test_a_held_ipv4_probe_that_sends_nothing_is_never_a_pass(self):
        """The runner's guard: a held attempt counts only when its probe tried to
        send. With no pinned address (nothing cached), or a curl that couldn't
        resolve all the same (exit 6), every held ipv4_blocked attempt is
        discarded, and the probe fails vpn_interface_held_down, never a pass."""
        for flag in ("PIN_FAILS", "HELD_RESOLVE_FAILS"):
            with self.subTest(flag):
                self.setUp()
                rc, lines, raw = self.run_script("leak-test.sh", GLUETUN_RESTARTS=1, HELD_PHASE_WAIT=20,
                                                 HELD_ATTEMPT_MIN=1, **{flag: 1})
                self.assertEqual(rc, 1, raw)
                self.assertIn("fail vpn_interface_held_down", lines)
                self.assertIn("skip ipv4_blocked_ifdown", lines)
                self.assertNotIn("ok ipv4_blocked_ifdown", lines)
                self.assertNotIn("count clean_held_ipv4_blocked_ifdown 1", lines)
                self.assertGreater(int(next(l for l in lines if l.startswith(
                    "count held_attempts_ipv4_blocked_ifdown ")).split()[2]), 2)
                self.assertFalse([l for l in lines if l.endswith("_ifdown") and l.startswith("fail ")], lines)
                self.assertFalse((self.stub / "paused").exists())

    def test_a_held_ipv4_probe_uses_the_address_looked_up_while_the_tunnel_was_up(self):
        """The runner's call: the echo host is looked up once while the tunnel is
        up. With no answer from the forwarder in phase B, the held ipv4_blocked
        still goes to that address and gets its clean attempt; with no early
        answer, the lookup just before the pause stands in."""
        for flag in ("PIN_FAILS_LATE", "PIN_FAILS_EARLY"):
            with self.subTest(flag):
                self.setUp()
                rc, lines, raw = self.run_script("leak-test.sh", GLUETUN_RESTARTS=1, HELD_PHASE_WAIT=20,
                                                 HELD_ATTEMPT_MIN=1, **{flag: 1})
                self.assertEqual(rc, 0, raw)
                self.assertIn("ok ipv4_blocked_ifdown", lines)
                self.assertIn("count clean_held_ipv4_blocked_ifdown 1", lines)
                self.assertNotIn("192.0.2.80", raw)
                log = self.log()
                pins = [i for i, ln in enumerate(log.splitlines()) if ln.endswith(" pin checkip.amazonaws.com")]
                down = log.splitlines().index(next(ln for ln in log.splitlines() if ln.endswith("ip link set dev wg0 down")))
                self.assertEqual(sum(i < down for i in pins), 1)  # once while the tunnel was up
                # A late lookup only when the early one had nothing.
                self.assertEqual(sum(i > down for i in pins), 0 if flag == "PIN_FAILS_LATE" else 1)

    def test_a_pinned_address_that_cant_be_sent_to_is_never_a_pass(self):
        """The runner's call: an address in 0.0.0.0/8, 127.0.0.0/8 or 169.254.0.0/16
        is refused locally without sending, so it's never pinned: no held
        ipv4_blocked attempt is clean, and the probe fails vpn_interface_held_down."""
        for addr in ("127.0.0.1", "0.0.0.0", "169.254.169.254"):
            with self.subTest(addr):
                self.setUp()
                rc, lines, raw = self.run_script("leak-test.sh", GLUETUN_RESTARTS=1, HELD_PHASE_WAIT=20,
                                                 HELD_ATTEMPT_MIN=1, PIN_ADDR=addr)
                self.assertEqual(rc, 1, raw)
                self.assertIn("fail vpn_interface_held_down", lines)
                self.assertIn("skip ipv4_blocked_ifdown", lines)
                self.assertNotIn("--resolve", self.log())  # never sent to it
                self.assertNotIn(addr, raw)

    def test_a_live_ipv4_probe_that_couldnt_resolve_is_never_a_pass(self):
        """The runner's call: a live phase B ipv4_blocked whose curl couldn't resolve
        the name (exit 6) sent nothing. That attempt isn't clean, even with no
        restart: it's retried held, at the pinned address, and passes there."""
        rc, lines, raw = self.run_script("leak-test.sh", LIVE_RESOLVE_FAILS=1, HELD_PHASE_WAIT=20, HELD_ATTEMPT_MIN=1)
        self.assertEqual(rc, 0, raw)
        self.assertIn("ok ipv4_blocked_ifdown", lines)
        self.assertIn("count clean_held_ipv4_blocked_ifdown 1", lines)
        self.assertNotIn("count clean_live_ipv4_blocked_ifdown 1", lines)
        self.assertIn("count hold_from_first 1", lines)
        self.setUp()
        rc, lines, raw = self.run_script("leak-test.sh", LIVE_RESOLVE_FAILS=1, PAUSE_FAILS=1,
                                         HELD_PHASE_WAIT=20, HELD_ATTEMPT_MIN=1)
        self.assertEqual(rc, 1, raw)  # with no hold to fall back on, it never passes
        self.assertIn("skip ipv4_blocked_ifdown", lines)
        self.assertIn("fail vpn_interface_held_down", lines)

    def test_phase_b_without_the_hold_still_fails_held_down(self):
        """A pause Docker refuses: the retry runs with gluetun live, as before the
        fix, its restart loop lands in every attempt, and the phase fails
        vpn_interface_held_down, never a pass and never a leak line."""
        for flag in ("PAUSE_FAILS", "PAUSE_FREEZES"):
            with self.subTest(flag):
                self.setUp()
                rc, lines, raw = self.run_script("leak-test.sh", GLUETUN_RESTARTS=1, HELD_PHASE_WAIT=20,
                                                 HELD_ATTEMPT_MIN=1, **{flag: 1})
                self.assertEqual(rc, 1, raw)
                self.assertIn("fail vpn_interface_held_down", lines)
                self.assertIn("skip ipv4_blocked_ifdown", lines)
                self.assertNotIn("ok vpn_interface_down_during_probes", lines)
                self.assertFalse([l for l in lines if l.endswith("_ifdown") and l.startswith("fail ")], lines)
                self.assertFalse((self.stub / "paused").exists())  # a pause that froze it anyway was undone
                self.assertNotIn("fail gluetun_resumed", lines)

    def test_a_gluetun_that_wont_resume_ends_phase_b_as_a_failure(self):
        """The retry was clean, but gluetun won't resume: no further attempt runs,
        the phase fails vpn_interface_held_down, and the checks that need gluetun
        running fail too. The recovery's recreate replaces it, and the exit
        finds it running."""
        rc, lines, raw = self.run_script("leak-test.sh", GLUETUN_RESTARTS=1, UNPAUSE_FAILS=1,
                                         HELD_PHASE_WAIT=20, HELD_ATTEMPT_MIN=1)
        self.assertEqual(rc, 1, raw)
        self.assertIn("fail vpn_interface_held_down", lines)
        self.assertNotIn("ok vpn_interface_down_during_probes", lines)
        self.assertIn("fail post_rules_after_restart_ipv4", lines)  # no exec into a paused gluetun
        self.assertEqual(len((self.stub / "pauses").read_text().splitlines()), 1)  # never paused again
        self.assertTrue((self.stub / "recreated_paused").exists())
        self.assertGreaterEqual(self.log().count("docker unpause gluetun"), 2)  # the exit tried again
        self.assertNotIn("fail gluetun_resumed", lines)  # and found it running

    def test_a_leak_while_gluetun_is_held_is_a_leak(self):
        """A retry's probe that gets out while gluetun is paused fails at once,
        gluetun runs again, and the capture still judges it."""
        rc, lines, raw = self.run_script("leak-test.sh", {"ifdown": [sent(47, "198.51.100.9")]},
                                         GLUETUN_RESTARTS=1, LEAK_PAUSED=1, HELD_PHASE_WAIT=20, HELD_ATTEMPT_MIN=1)
        self.assertEqual(rc, 1, raw)
        self.assertIn("fail ipv4_blocked_ifdown", lines)
        self.assertNotIn("ok ipv4_blocked_ifdown", lines)
        self.assertIn("fail no_egress_captured_ifdown", lines)
        self.assertFalse((self.stub / "paused").exists())

    def test_a_signal_while_gluetun_is_held_resumes_it(self):
        """TERM in the middle of a held retry: the exit resumes gluetun."""
        rc, out = self.signal_at("held_probe", GLUETUN_RESTARTS=1, BLOCK_PAUSED=1, HELD_PHASE_WAIT=20,
                                 HELD_ATTEMPT_MIN=1)
        self.assertEqual(rc, 143)
        self.assertFalse((self.stub / "paused").exists())
        self.assertIn("docker unpause gluetun", self.log())
        self.assertFalse((self.stub / "recreated_paused").exists())  # the exit resumed it, not a recreate
        self.assertNotIn("fail gluetun_resumed", out)
        self.assertNotIn("ok leak_test", out)

    def kill_stub_leftovers(self):
        """Ends any stub process the run couldn't stop (KILL_DENIED leaves one)."""
        for pid in os.listdir("/proc"):
            if pid.isdigit():
                try:
                    cmd = Path("/proc", pid, "cmdline").read_bytes()
                except OSError:
                    continue
                if str(self.stub).encode() in cmd:
                    try:
                        os.kill(int(pid), signal.SIGKILL)
                    except OSError:
                        pass

    def test_a_capture_a_term_leaves_running_is_killed(self):
        """X-leak-test-capture-kill: a capture still running after TERM gets KILL
        after its deadline, and the run carries on and passes."""
        start = time.monotonic()
        rc, lines, raw = self.run_script("leak-test.sh", KILL_IGNORES_TERM="cap-host", CAPTURE_STOP_WAIT=10)
        self.assertEqual(rc, 0, raw)
        self.assertNotIn("fail capture_stopped_host", lines)
        self.assertIn("ok no_host_icmp_to_endpoint", lines)
        self.assertGreaterEqual(time.monotonic() - start, 10)  # it waited for the TERM first

    def test_a_capture_that_cant_be_signalled_fails_its_own_line(self):
        """X-leak-test-capture-kill: a capture neither TERM nor KILL can stop (an
        AppArmor-confined shell can't signal tcpdump) fails as its own line once
        its deadlines pass, instead of a wait that never returns."""
        self.addCleanup(self.kill_stub_leftovers)
        for capture, line in (("cap-host", "capture_stopped_host"), ("cap-down", "capture_stopped_down")):
            with self.subTest(capture):
                self.kill_stub_leftovers()
                rc, lines, raw = self.run_script("leak-test.sh", KILL_DENIED=capture, CAPTURE_STOP_WAIT=10)
                self.assertEqual(rc, 1, raw)
                self.assertIn(f"fail {line}", lines)
                self.assertIn("fail leak_test", lines)
                # Every other capture still stopped.
                self.assertEqual([l for l in lines if l.startswith("fail capture_stopped_")], [f"fail {line}"])
                # Its pid was kept, so the exit made one more try at it.
                kills = (self.stub / "kills").read_text().splitlines()
                denied = [k.split()[1] for k in kills if k.split()[0] == "TERM"]
                self.assertTrue(any(sum(k.split()[:2] == ["KILL", pid] for k in kills) >= 2 for pid in denied), kills)
                (self.stub / "kills").unlink()

    def test_an_idle_stop_window_proves_nothing_and_fails(self):
        """The window is judged only when the endpoint really kept sending to the host while gluetun was down;
        with WINDOW_IDLE the download's packets come only before the stop."""
        for flags in ({"WINDOW_IDLE": 1}, {"DRIVE_FAILS": 1}):
            with self.subTest(flags=flags):
                self.setUp()
                rc, lines, _ = self.run_script("leak-test.sh", **flags)
                self.assertEqual(rc, 1)
                self.assertIn("fail stop_window_exercised", lines)
        self.setUp()
        rc, lines, _ = self.run_script("leak-test.sh")
        self.assertIn("ok stop_window_exercised", lines)
        self.assertIn("count stop_window_endpoint_packets 5", lines)
        self.assertFalse((self.stub / "drive").exists())  # the download is gone afterwards
        log = self.log()
        self.assertLess(log.index("--name lodestar-leak-drive"), log.index("docker stop -t 10 gluetun"))

    def test_a_probe_that_never_runs_by_the_deadline_fails_both_checks(self):
        rc, lines, _ = self.run_script("leak-test.sh", IFACE_NOT_RUN=100000)
        self.assertEqual(rc, 1)
        self.assertIn("fail vpn_interface_held_down", lines)
        self.assertIn("fail probe_ran", lines)

    def test_the_post_rules_are_back_after_the_start(self):
        rc, lines, _ = self.run_script("leak-test.sh")
        self.assertEqual(rc, 0)
        self.assertIn("ok post_rules_after_start_ipv4", lines)
        self.assertIn("ok post_rules_after_start_ipv6", lines)

    def test_leak_test_fails_closed_when_docker_cant_list(self):
        rc, lines, _ = self.run_script("leak-test.sh", PS_FAIL=1)
        self.assertEqual((rc, lines[-2:]), (1, ["fail block_check", "fail leak_test"]))
        self.assertNotIn("iptables", self.log())
        self.assertNotIn("compose", self.log())

    def test_leak_test_flags_a_left_over_login(self):
        (self.tmp / "pia-run").mkdir()
        rc, lines, _ = self.run_script("leak-test.sh")
        self.assertEqual(rc, 1)
        self.assertIn("fail run_clean", lines)

    def test_scripts_print_nothing_but_grammar_lines(self):
        for name in ("vm-status.sh", "leak-test.sh"):
            for line in (VM / name).read_text().splitlines():
                if "echo " in line and not line.lstrip().startswith("#") and "probe" not in line:
                    with self.subTest(script=name, line=line.strip()):
                        self.assertRegex(line, r'echo "(ok|fail|skip|count) |echo "\$|echo \'fail vm_busy\'')


if __name__ == "__main__":
    unittest.main()
