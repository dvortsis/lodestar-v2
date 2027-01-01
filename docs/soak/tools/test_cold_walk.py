"""X-walk-sheet: the cold walk's script (cold_walk/walk.sh).

`Script` runs it on stand-ins for Docker, the firewall, systemd and the leak test, in a copy whose
fixed paths point into a temporary folder; the host guard is block-lib.sh's own. `RealDocker` runs
the same script with a real Docker and real iptables, and a made-up VPN container and Lodestar. It
needs root and pulls images, so it runs only by hand:

    COLD_WALK_DOCKER=1 python3 -m unittest docs/soak/tools/test_cold_walk.py
"""

import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
VM = REPO / "infra/fleet/steps/vm"
COMMIT, DIGEST = "c" * 40, "sha256:" + "d" * 64
GHCR = "ghcr.io/dvortsis/lodestar-v2"
PASSWORD = "correct-horse-battery"

# One stand-in for every program the script asks something of. Its state is files in $ST.
STUB = r'''
import json, os, pathlib, sys, time
st = pathlib.Path(os.environ["ST"])
name, args = pathlib.Path(sys.argv[1]).name, sys.argv[2:]
with open(st / "calls", "a") as f: f.write(" ".join([name, *args]).replace("\n", " ") + "\n")
def lines(n): return (st / n).read_text().split("\n")[:-1] if (st / n).exists() else []
def save(n, rows): (st / n).write_text("".join(r + "\n" for r in rows))
def has(n): return (st / n).exists()
def end(code=0, text=None):
    if text is not None: print(text)
    sys.exit(code)
if name == "systemctl": end(0, "active" if args[1] == "cold-walk-backstop.timer" else "inactive")
if name == "pgrep": end(0 if lines("strays") else 1, "\n".join(lines("strays")) or None)
if name == "stat": end(0, "root 600")
if name == "df": end(0, "Avail\n 90G")
if name == "chown": end()
if name == "iptables":
    table = args[args.index("-t") + 1] if "-t" in args else "filter"
    args = [a for i, a in enumerate(args) if a != "-t" and (i == 0 or args[i - 1] != "-t")]
    op, chain, rule = args[0], args[1], args[2:]
    if op == "-I": rule = rule[1:]
    key, rules = f"ipt.{table}.{chain}", lines(f"ipt.{table}.{chain}")
    text = f"-A {chain} " + " ".join(rule)
    if op == "-S": end(0, "\n".join([f"-P {chain} ACCEPT", *rules]))
    if op == "-C": end(0 if text in rules else 1)
    if op == "-I": save(key, [text, *rules]); end()
    if op == "-D":
        if text not in rules: end(1)
        rules.remove(text); save(key, rules); end()
    end(2)
if name != "docker": end(99)
if args[0] == "-H":  # the walk's own daemon
    args = args[2:]
    if args[0] == "load": sys.stdin.read(); end(0, "Loaded image ID: sha256:" + "1" * 64)
    if args[0] == "inspect": end(0, os.environ.get("WALKED", "sha256:" + "1" * 64))
    if "--entrypoint" in args and "node" in args: end(0, os.environ.get("NOTICE_SERVED", "7"))
    end()
own = lines("own")
if args[0] == "ps":
    if "-q" in args: end(0, "\n".join(r.split()[0] for r in own))
    end(0, "\n".join(own))
if args[0] in ("volume", "network"): end(0, "\n".join(lines(args[0])))
if args[:2] == ["image", "ls"]: end(0, "\n".join(lines("images")))
if args[:2] == ["image", "inspect"]:
    have = [r for r in lines("images") if r.split()[1] == args[-1]]
    if not have: end(1)
    end(0, os.environ.get("LABEL", "c" * 40) if "Labels" in " ".join(args) else have[0].split()[0])
if args[0] == "pull": save("images", [*lines("images"), f"sha256:{len(lines('images')):064d} {args[-1]}"]); end()
if args[0] == "rmi": save("images", [r for r in lines("images") if r.split()[1] != args[-1]]); end()
if args[0] == "save": end(0, "image")
if args[0] == "exec":
    if not any(r.endswith(" gluetun") for r in own): end(1)
    end(0, "-P OUTPUT DROP")
if args[0] == "run" and "dockerd" in args: pathlib.Path(args[args.index("-H") + 1][7:]).touch()
if args[0] == "run": save("own", [*own, "f" * 64 + " lodestar-walk"]); end(0, "f" * 64)
if args[0] == "stop": save("own", [r for r in own if r.split()[0] != args[-1]]); end()
if args[0] == "rm":
    if has("stuck"): end(1)
    save("own", [r for r in own if r.split()[1] != args[-1]]); end()
if args[0] == "inspect":
    who = [r for r in own if r.split()[1] == args[-1]]
    if not who: print("Error response from daemon: No such container", file=sys.stderr); end(1)
    text = " ".join(args)
    if "Health" in text: end(0, "healthy")
    if "State.Pid" in text: end(0, "1")
    if "StartedAt" in text: end(0, f"{who[0].split()[0]} 2026-12-30T10:00:00Z true")
    if "State.Running" in text: end(0, "true")
    end(0, "sha256:" + "a" * 64)
end(98)
'''
PROGRAMS = ("docker", "iptables", "systemctl", "pgrep", "stat", "df", "chown")
LEAK = '#!/bin/sh\necho "leak-test" >> "$ST/calls"\nn=$(grep -c "^leak-test" "$ST/calls")\n' \
       'if [ -e "$ST/leak$n" ]; then echo "fail leak_test"; exit 1; fi\necho "ok leak_test"\n'


class Base(unittest.TestCase):
    registry = GHCR
    parent = None

    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="cold-walk-", dir=self.parent)
        self.addCleanup(temp.cleanup)
        self.tmp = Path(temp.name)
        self.walk, self.run_dir, self.bin = self.tmp / "srv", self.tmp / "run", self.tmp / "bin"
        self.report, self.stack, self.st = self.tmp / "report", self.tmp / "stack", self.tmp / "st"
        root = self.tmp / "root"
        vm, tools = root / "infra/fleet/steps/vm", root / "docs/soak/tools/cold_walk"
        for d in (self.bin, self.report, self.st, self.stack / "secrets", vm, tools):
            d.mkdir(parents=True)
        # The script as it is, with its fixed paths moved into this folder.
        text = (HERE / "cold_walk/walk.sh").read_text(encoding="utf-8")
        for real, here in (("/srv/lodestar-walk", self.walk), ("/run/lodestar-walk", self.run_dir),
                           ("/usr/local/bin", self.bin), ("/etc/lodestar-bench/paused", self.tmp / "paused"),
                           (GHCR, self.registry), ("\nPATH=/usr/sbin:", f"\nPATH={self.tmp / 'stubs'}:/usr/sbin:")):
            self.assertIn(real, text)
            text = text.replace(real, str(here))
        (tools / "walk.sh").write_text(text, encoding="utf-8")
        shutil.copy(HERE / "cold_walk/browser.js", tools)
        self.script = tools / "walk.sh"
        for d in (vm, self.stack):
            shutil.copy(VM / "compose.yaml", d)
            shutil.copy(VM / "block-lib.sh", d)
            (d / "leak-test.sh").write_text(LEAK)
        (self.stack / "secrets/wg0.conf").write_text("[Peer]\nEndpoint = 192.0.2.10:1337\n")
        (self.stack / "secrets/wg0.conf").chmod(0o600)
        (self.tmp / "paused").touch()
        (self.report / "walker").write_text("1234\n")
        self.stubs = self.tmp / "stubs"
        self.stubs.mkdir()
        self.env = {**os.environ, "ST": str(self.st), "WALK_HEALTH_WAIT": "10", "WALK_LIMIT": "60"}
        self.args = [str(self.stack), str(self.report), "X-coldstart-walk-1", f"{self.registry}@{DIGEST}", "nightly", COMMIT, "7"]

    def stub(self, *programs):
        (self.tmp / "stub.py").write_text(STUB)
        for name in programs:
            (self.stubs / name).write_text(f'#!/bin/sh\nexec "{sys.executable}" -I "{self.tmp}/stub.py" "$0" "$@"\n')
            (self.stubs / name).chmod(0o755)

    def start(self, *mode):
        with open(self.tmp / "out", "w") as out:
            p = subprocess.Popen(["/bin/bash", str(self.script), *mode, *self.args], env=self.env, stdout=out, stderr=out)
        self.addCleanup(lambda: p.poll() is None and (p.kill(), p.wait()))
        return p

    def said(self):
        return (self.tmp / "out").read_text()

    def until(self, p, text, seconds=60):
        deadline = time.monotonic() + seconds
        while text not in self.said():
            if p.poll() is not None or time.monotonic() > deadline:
                self.fail(f"no {text!r}: {self.said()}\n{(self.report / 'errors.log').read_text()}")
            time.sleep(0.05)

    def finish(self, p, seconds=60):
        p.wait(seconds)
        return p.returncode, self.said()

    def again(self):
        """A new folder and a new state, for the next case of a test."""
        self.doCleanups()
        self.setUp()

    def whole(self, *mode):
        return self.finish(self.start(*mode))


class Script(Base):
    def setUp(self):
        super().setUp()
        self.stub(*PROGRAMS)
        (self.st / "own").write_text("a" * 64 + " gluetun\n" + "b" * 64 + " other\n")
        (self.st / "images").write_text("sha256:" + "a" * 64 + " vpn:1\n")
        (self.st / "calls").touch()

    def calls(self):
        return (self.st / "calls").read_text().splitlines()

    def ready(self):
        p = self.start()
        self.until(p, "ok walk_ready")
        return p

    def assert_clean(self):
        for wrapper in self.bin.iterdir():  # what's left of them refuses, until back.sh takes it away
            r = subprocess.run([str(wrapper), "ps"], capture_output=True, text=True)
            self.assertEqual((r.returncode, r.stderr), (1, "The walk has ended.\n"))
        self.assertNotIn("lodestar-walk", (self.st / "own").read_text())
        self.assertEqual((self.st / "images").read_text().count("\n"), 1)
        self.assertEqual("".join(f.read_text() for f in self.st.glob("ipt.*")), "")
        self.assertFalse(self.run_dir.exists())

    def test_a_walk_from_start_to_end(self):
        p = self.ready()
        self.assertEqual(sorted(x.name for x in self.bin.iterdir()), ["docker", "walk-browser"])
        self.assertIn(f"-H unix://{self.run_dir}/docker.sock", (self.bin / "docker").read_text())
        self.assertEqual(sum(f.read_text().count("lodestar-leak-host") for f in self.st.glob("ipt.*")), 2)
        self.assertEqual(list(self.walk.iterdir()), [])  # the fresh session's folder is empty
        (self.report / "stop.request").touch()
        code, said = self.finish(p)
        self.assertEqual((code, said.splitlines()[-1]), (0, "ok walk"), said)
        for line in ("ok leak1", "ok guard_held", "ok notice_version", "saw stop: asked", "ok same_vpn", "ok same_stack",
                     "ok same_images", "ok vpn_healthy", "ok guard_released", "ok leak2"):
            self.assertIn(line, said)
        self.assert_clean()
        calls = self.calls()
        daemon = next(c for c in calls if c.startswith("docker run"))
        for part in ("--network container:gluetun", "--iptables=false", "--ip-forward=false", "--bridge=none", "--restart no"):
            self.assertIn(part, daemon)
        self.assertNotIn(str(self.stack), daemon)
        # The leak test before the daemon, and again once it's gone.
        order = [c.split()[0] + " " + c.split()[1] if c.startswith("docker r") else c for c in calls
                 if c == "leak-test" or c.startswith(("docker run", "docker rm "))]
        self.assertEqual(order, ["leak-test", "docker run", "docker rm", "leak-test"])
        own = [c for c in calls if c.startswith("docker ") and not c.startswith("docker -H")]
        self.assertEqual([c for c in own if "prune" in c or re.search(r"^docker (rm|stop|restart|kill|start)\b.*gluetun", c)], [])

    def test_the_session_s_user_gets_the_folder_and_the_socket_before_the_walk(self):
        p = self.ready()
        calls = self.calls()
        given = calls.index(f"chown 1234 {self.walk} {self.run_dir}/docker.sock")
        self.assertLess(given, next(i for i, c in enumerate(calls) if " --name gluetun " in c))
        p.terminate()
        self.finish(p)
        for text in (None, "", "claude\n", "-1\n", "1234 5\n"):
            with self.subTest(text):
                self.again()
                (self.report / "walker").unlink()
                if text is not None:
                    (self.report / "walker").write_text(text)
                self.assertEqual(self.whole(), (1, "fail walker_known\n"))

    def test_no_walk_starts_without_a_leak_test_that_passed(self):
        (self.st / "leak1").touch()
        code, said = self.whole()
        self.assertEqual(code, 1)
        self.assertIn("fail leak1", said)
        self.assertFalse([c for c in self.calls() if c.startswith("docker run")])
        self.assert_clean()

    def test_what_stops_a_walk(self):
        def vpn(): (self.st / "own").write_text((self.st / "own").read_text().replace("a" * 64, "e" * 64))
        def own(): (self.st / "own").write_text((self.st / "own").read_text() + "9" * 64 + " lodestar\n")
        def gone(): (self.st / "own").write_text("a" * 64 + " gluetun\n" + "b" * 64 + " other\n")
        for why, change, failed in (("vpn_changed", vpn, "fail same_vpn"), ("own_docker_used", own, "fail walk"),
                                    ("daemon_gone", gone, "fail walk")):
            with self.subTest(why):
                self.again()
                p = self.ready()
                change()
                code, said = self.finish(p)
                self.assertEqual(code, 1)
                for line in (f"saw stop: {why}", failed, "ok leak2", "fail walk"):
                    self.assertIn(line, said)
                self.assert_clean()
                if why == "own_docker_used":
                    self.assertIn("docker stop -t 5 " + "9" * 64, self.calls())

    def test_a_lodestar_without_docker_ends_the_walk_and_is_not_killed(self):
        p = self.ready()
        outside = subprocess.Popen(["sleep", "600"])
        self.addCleanup(lambda: (outside.kill(), outside.wait()))
        (self.st / "strays").write_text(f"{outside.pid}\n")
        code, said = self.finish(p)
        self.assertEqual(code, 1)
        self.assertIn("saw stop: lodestar_outside", said)
        self.assertIn("fail nothing_outside", said)
        self.assertIsNone(outside.poll())

    def test_the_time_limit_and_a_signal_end_it_too(self):
        self.env["WALK_LIMIT"] = "1"
        code, said = self.whole()
        self.assertEqual(code, 0, said)
        self.assertIn("saw stop: time_limit", said)
        self.assert_clean()
        self.again()
        p = self.ready()
        p.terminate()
        code, said = self.finish(p)
        self.assertEqual(code, 1)
        for line in ("fail cut_off", "ok walk_down", "ok guard_released", "ok leak2"):
            self.assertIn(line, said)
        self.assert_clean()

    def test_a_killed_walk_is_taken_down_and_ended_alone(self):
        p = self.ready()
        p.kill()
        p.wait(30)
        code, said = self.whole("--down")
        self.assertEqual((code, said), (0, "ok walk_down\n"))
        self.assertIn("lodestar-leak-host", "".join(f.read_text() for f in self.st.glob("ipt.*")))  # until the end
        code, said = self.whole("--end")  # all is in order again, but nobody watched it to its end
        self.assertEqual((code, said.splitlines()[-1]), (1, "fail walk"), said)
        for line in ("fail cut_off", "ok same_vpn", "ok guard_released", "ok leak2"):
            self.assertIn(line, said)
        self.assert_clean()

    def test_the_end_alone_remembers_a_finding_and_compares_once(self):
        p = self.ready()
        (self.st / "strays").write_text(f"{os.getpid()}\n")
        self.finish(p)
        (self.st / "strays").unlink()
        # The second leak test has made the VPN container again.
        (self.st / "own").write_text((self.st / "own").read_text().replace("a" * 64, "e" * 64))
        code, said = self.whole("--end")
        self.assertEqual((code, said.splitlines()[-1]), (1, "fail walk"), said)
        self.assertIn("saw compared_before", said)
        self.assertNotIn("fail same_vpn", said)

    def test_a_vpn_container_that_is_gone_hides_no_other_list(self):
        p = self.ready()
        self.env["WALK_HEALTH_WAIT"] = "1"
        (self.st / "own").write_text("b" * 64 + " other\n" + "f" * 64 + " lodestar-walk\n")
        code, said = self.finish(p)
        self.assertEqual(code, 1)
        for line in ("saw stop: vpn_changed", "fail same_vpn", "fail same_vpn_rules", "fail same_containers", "ok same_stack",
                     "ok same_images", "fail vpn_healthy"):
            self.assertIn(line, said)

    def test_an_image_the_session_pulled_itself_is_named(self):
        self.env["WALKED"] = "sha256:" + "2" * 64
        p = self.ready()
        (self.report / "stop.request").touch()
        code, said = self.finish(p)
        self.assertEqual(code, 1)
        self.assertIn("fail same_lodestar", said)

    def test_a_daemon_that_stays_keeps_the_guard(self):
        p = self.ready()
        (self.st / "stuck").touch()
        (self.report / "stop.request").touch()
        code, said = self.finish(p)
        self.assertEqual(code, 1)
        self.assertIn("fail walk_down\nfail guard_kept\n", said)
        self.assertNotIn("leak2", said)
        self.assertIn("lodestar-leak-host", "".join(f.read_text() for f in self.st.glob("ipt.*")))

    def test_another_notice_or_another_commit_starts_nothing(self):
        for name, value, line in (("NOTICE_SERVED", "8", "count notice_version_served 8\nfail notice_version"),
                                  ("LABEL", "e" * 40, "fail image_commit")):
            with self.subTest(name):
                self.again()
                self.env[name] = value
                code, said = self.whole()
                self.assertEqual(code, 1)
                self.assertIn(line, said)
                self.assertNotIn("walk_ready", said)
                self.assert_clean()

    def test_what_is_there_already_is_never_replaced(self):
        for line, make in (("wrappers_free", lambda: (self.bin / "docker").write_text("theirs")),
                           ("walk_fresh", lambda: self.walk.mkdir()),
                           ("bench_paused", lambda: (self.tmp / "paused").unlink())):
            with self.subTest(line):
                self.again()
                make()
                code, said = self.whole()
                self.assertEqual((code, said), (1, f"fail {line}\n"))
                self.assertFalse([c for c in self.calls() if c.startswith(("docker run", "docker rm", "leak"))])
        self.again()
        (self.bin / "docker").write_text("theirs")
        self.whole("--down")
        self.assertEqual((self.bin / "docker").read_text(), "theirs")

    def test_the_report_is_held_back_when_it_says_too_much(self):
        self.walk.mkdir()
        (self.walk / "password").write_text(PASSWORD + "\n")
        good = "# Report\n- 2.4 step 3: \"Set `image:`\" didn't say where. Page at 127.0.0.1:8090, 14:05:33Z.\n"
        (self.walk / "report.md").write_text(good)
        code, said = self.whole("--report")
        self.assertEqual((code, said), (0, good))
        self.assertEqual((self.report / "report.md").read_text(), good)
        key = "qK7" + "Zx9+/" * 8 + "="
        for text, kind in ((f"I chose {PASSWORD}.", "password"), (PASSWORD.upper(), "password"), ("magnet:?x", "magnet"),
                           ("hash " + "ab" * 20, "hash"), ("x" + "ab" * 34, "hash"), ("ab" * 20 + "c", "hash"),
                           (f"key {key}", "key"), ("token 12AB-34CD-56EF-7890", "token"), ("token 12ab-34cd-56ef-7890", "token"),
                           ("at 2606:4700::1111", "address"), ("at fe80::1", "address"), ("at 2001:db8::5", "address"),
                           ("saw 203.0.113.9", "address"), ("at 2001:db8:1:2::1", "address"),
                           ("in /srv/lodestar-walk/x", "path"), ("file:///srv/x", "path"), ("see `/etc/hosts`", "path"),
                           ("(/usr/bin/docker)", "path"), ("I was in /root", "path"), ("/root", "path"), ("~/x", "path")):
            self.report_is(good + text + "\n")
            code, said = self.whole("--report")
            self.assertEqual(code, 1, text)
            self.assertIn(f"fail report_line {kind} 3\n", said)
            self.assertNotIn(text, said)
            self.assertEqual((self.report / "report.copy").read_text(), "")
        # A link into the guide isn't a path on this machine.
        link = good + "- https://github.com/dvortsis/lodestar-v2/blob/main/docs/user/03-keep-lodestar-safe.md and `./data:/data`\n"
        self.report_is(link)
        self.assertEqual(self.whole("--report"), (0, link))

    def report_is(self, text):
        (self.walk / "report.md").write_bytes(text if isinstance(text, bytes) else text.encode())

    def test_bytes_that_blind_a_search_hide_nothing(self):
        self.walk.mkdir()
        (self.walk / "password").write_text(PASSWORD + "\n")
        self.report_is(b"# Report\n\0\n" + PASSWORD.encode())
        self.assertEqual(self.whole("--report"), (1, "fail report_text\n"))
        self.report_is(b"# Report\ncut \xe2\x82 " + PASSWORD.encode() + b" \xff /etc/x\n")
        for locale in ("C", "C.UTF-8"):
            self.env["LC_ALL"] = locale
            self.assertEqual(self.whole("--report"), (1, "fail report_line password 2\nfail report_line path 2\nfail report\n"))

    def test_a_password_file_that_isnt_the_password_alone_is_refused(self):
        self.walk.mkdir()
        self.report_is(f"# Report\nI chose {PASSWORD}.\n")
        for text in (f"{PASSWORD}\nadmin\n", f"Password: {PASSWORD}\n", f"Password:{PASSWORD}\n", f"{PASSWORD} \n",
                     f"{PASSWORD}\r\n", f"{PASSWORD}\n\n", f"{PASSWORD}\0\n", "short\n", ""):
            with self.subTest(text):
                (self.walk / "password").write_text(text, newline="")
                self.assertEqual(self.whole("--report"), (1, "fail password_file\n"))
        (self.walk / "password").unlink()
        self.report_is("# Report\nStuck before it.\n")
        self.assertEqual(self.whole("--report"), (0, "saw no_password\n# Report\nStuck before it.\n"))

    def test_what_is_printed_is_what_was_checked(self):
        self.walk.mkdir()
        (self.walk / "password").write_text(PASSWORD)
        self.report_is("# Report\n")
        # A session still at work writes right after the copy was made (`tr` is the first to read that).
        (self.stubs / "tr").write_text(f'#!/bin/sh\necho "{PASSWORD}" >> "{self.walk}/report.md"\nexec /usr/bin/tr "$@"\n')
        (self.stubs / "tr").chmod(0o755)
        self.assertEqual(self.whole("--report"), (0, "# Report\n"))
        self.assertIn(PASSWORD, (self.walk / "report.md").read_text())


class Sheet(unittest.TestCase):
    """walk.md's own commands, where a slip would undo what the script keeps."""

    def setUp(self):
        self.text = (REPO / "docs/operations/v1-testerbox/walk.md").read_text(encoding="utf-8")
        self.blocks = re.findall(r"```sh\n(.*?)```", self.text, re.S)

    def block(self, part):
        found = [b for b in self.blocks if part in b]
        self.assertEqual(len(found), 1, part)
        return found[0]

    def test_the_backstop_leaves_the_refusing_wrappers(self):
        with tempfile.TemporaryDirectory() as temp:
            tmp = Path(temp)
            here = lambda s: s.replace("/usr/local/bin", f"{tmp}/bin").replace("/etc/lodestar-bench", f"{tmp}/bench")
            stubs = tmp / "stubs"
            for d in (tmp / "bin", tmp / "bench", stubs):
                d.mkdir()
            for name in ("systemctl", "docker"):
                (stubs / name).write_text("#!/bin/sh\n")
                (stubs / name).chmod(0o755)
            for f in ("bin/docker", "bin/walk-browser"):
                (tmp / f).write_text("#!/bin/sh\n# lodestar-walk\necho 'The walk has ended.' >&2; exit 1\n")
            for f in ("bench/paused", "loop-paused", "timers", "walk.sh"):
                (tmp / f).touch()
            env = {"PATH": f"{stubs}:/usr/bin:/bin", "R": str(tmp), "W": str(tmp / "walk.sh"),
                   **{k: "x" for k in ("S", "ENTRY", "IMAGE", "TAG", "COMMIT", "NOTICE")}}
            run = lambda *c: subprocess.run(c, env=env, check=True, capture_output=True, text=True)
            made = "\n".join(re.findall(r'^cat > "\$R/back(?:stop)?\.sh" <<EOF\n.*?^EOF$', self.block("back.sh\" <<EOF"), re.S | re.M))
            run("/bin/bash", "-c", here(made))
            run("/bin/sh", str(tmp / "backstop.sh"))
            self.assertTrue((tmp / "backstop-fired").exists())
            self.assertEqual(len(list((tmp / "bin").iterdir())), 2)
            self.assertTrue((tmp / "bench/paused").exists())
            # The last step takes them away, and then the pause.
            last = self.block("xargs -r rm -f")
            run("/bin/bash", "-c", here("\n".join(l for l in last.splitlines() if l.startswith(("grep -ls", "hash -r", "sh ")))))
            self.assertEqual(list((tmp / "bin").iterdir()), [])
            self.assertFalse((tmp / "bench/paused").exists())

    def test_no_shell_answers_from_memory_which_docker_it_has(self):
        for part in ("docker ps --format '{{.Names}}' # gluetun", "xargs -r rm -f"):
            block = self.block(part)
            self.assertLess(block.index("hash -r"), block.index("command -v docker"))

    def test_the_end_alone_stops_the_backstop_first(self):
        block = self.block("--end")
        self.assertLess(block.index("systemctl stop cold-walk-backstop.timer"), block.index("systemd-run"))

    def test_step_1_asks_who_runs_it_and_who_calls_docker(self):
        block = self.block("echo fresh")
        self.assertTrue(block.startswith("id -u "))
        # What reaches the fresh session is its own user's, never root's.
        self.assertNotIn("CLAUDE.md", block)
        self.assertTrue(self.block("/srv/CLAUDE.md").startswith("id -u "))
        self.assertIn('echo "${SUDO_UID:-0}" > "$R/walker"', self.block("pause.sh\" <<EOF"))
        for folder in ("/etc/systemd/system", "/usr/lib/systemd/system", "/etc/cron*", "/var/spool/cron"):
            self.assertIn(folder, block)


@unittest.skipUnless(os.environ.get("COLD_WALK_DOCKER"), "needs root, a real Docker and image pulls: by hand")
class RealDocker(Base):
    registry = "localhost:5599/lodestar-v2"
    parent = "/var/tmp"  # the walk's daemon has a /tmp of its own
    LODESTAR = r'''
const h = require("http"); process.title = "lodestar";
h.createServer((q, a) => { if (q.url.endsWith("/notice")) return a.end('{"version":7}');
  a.setHeader("content-type", "text/html"); a.end("<title>Lodestar</title><button onclick=\"navigator.clipboard.writeText('copied')\">Copy</button>"); }).listen(8090);
'''

    def sh(self, *args, ok=True, **kw):
        r = subprocess.run(args, text=True, capture_output=True, timeout=300, **kw)
        if ok:
            self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout.strip() if ok else r

    def setUp(self):
        super().setUp()
        self.stub("systemctl", "df")
        self.env["WALK_LIMIT"] = "600"
        self.tmp.chmod(0o755)
        (self.report / "walker").write_text("65534\n")  # an ordinary user, as on testerbox
        self.assertEqual(self.sh("docker", "ps", "-aq", "--filter", "name=^(gluetun|lodestar.*|walk-registry)$"), "")
        for name in ("lodestar-walk", "gluetun", "walk-registry", "walk-stray"):
            self.addCleanup(lambda n=name: self.sh("docker", "rm", "-fv", n, ok=False))
        # A Lodestar that only serves a page, from a registry of its own, so it's pulled by digest.
        self.sh("docker", "run", "-d", "--name", "walk-registry", "-p", "127.0.0.1:5599:5000", "registry:2")
        box = self.tmp / "image"
        box.mkdir()
        (box / "s.js").write_text(self.LODESTAR)
        (box / "Dockerfile").write_text("FROM node:22-alpine\nCOPY s.js /s.js\nENTRYPOINT [\"node\",\"/s.js\"]\n"
                                        f"LABEL org.opencontainers.image.revision={COMMIT}\n")
        self.sh("docker", "build", "-q", "-t", f"{self.registry}:x", str(box))
        self.sh("docker", "push", "-q", f"{self.registry}:x")
        ref = self.sh("docker", "image", "inspect", "-f", "{{index .RepoDigests 0}}", f"{self.registry}:x")
        self.sh("docker", "rmi", f"{self.registry}:x")
        self.args[3] = ref
        # The real gluetun image with a tunnel that leads nowhere, called healthy.
        (self.stack / "secrets/wg0.conf").write_text(
            f"[Interface]\nPrivateKey = {'A' * 42}E=\nAddress = 10.77.0.2/32\n\n[Peer]\nPublicKey = {'B' * 42}E=\n"
            "AllowedIPs = 0.0.0.0/0\nEndpoint = 192.0.2.10:1337\n")
        self.sh("docker", "run", "-d", "--name", "gluetun", "--cap-add", "NET_ADMIN", "--device", "/dev/net/tun",
                "-e", "VPN_SERVICE_PROVIDER=custom", "-e", "VPN_TYPE=wireguard", "-e", "VPN_INTERFACE=wg0",
                "-p", "127.0.0.1:8090:8090", "--health-cmd", "true", "--health-interval", "1s",
                "-v", f"{self.stack}/secrets/wg0.conf:/gluetun/wireguard/wg0.conf:ro",
                "-v", f"{REPO}/packaging/companions/gluetun-post-rules.txt:/iptables/post-rules.txt:ro",
                re.search(r"image: (qmcgaw/gluetun@\S+)", (VM / "compose.yaml").read_text())[1])
        deadline = time.monotonic() + 60
        while "-o wg0 -j ACCEPT" not in self.sh("docker", "exec", "gluetun", "iptables", "-S", "OUTPUT", ok=False).stdout:
            self.assertLess(time.monotonic(), deadline)
            time.sleep(0.5)

    def lists(self):
        return [sorted(self.sh("docker", *a).split()) for a in (("ps", "-aq"), ("volume", "ls", "-q"), ("network", "ls", "-q"), ("image", "ls", "-aq"))]

    def test_a_whole_walk(self):
        before = self.lists()
        vpn = self.sh("docker", "inspect", "-f", "{{.Id}} {{.State.StartedAt}}", "gluetun")
        p = self.start()
        self.until(p, "ok walk_ready", 400)
        docker = str(self.bin / "docker")
        as_walker = {"user": 65534, "group": 65534, "extra_groups": [], "env": {**self.env, "HOME": "/nonexistent"}}
        mine = lambda *a, **kw: self.sh(*a, **as_walker, **kw)
        # What the guide has a person check, against the stand-in: the real container's own rules.
        rules = mine(docker, "exec", "gluetun", "iptables", "-S", "OUTPUT").splitlines()
        self.assertEqual(rules[0], "-P OUTPUT DROP")
        self.assertIn("CONNMARK --set-xmark 0x800000/0x800000", rules[1])
        # The right installation: Compose, joined to the VPN container. The page opens on this machine.
        (self.walk / "docker-compose.yml").write_text(
            f"services:\n  lodestar:\n    image: {self.registry}:nightly\n    container_name: lodestar\n"
            "    network_mode: container:gluetun\n    restart: unless-stopped\n    volumes: [data:/data]\nvolumes:\n  data:\n")
        mine(docker, "compose", "up", "-d", "--quiet-pull", cwd=self.walk)
        deadline = time.monotonic() + 60
        while "Lodestar" not in (page := self.sh("curl", "-s", "-m", "5", "http://127.0.0.1:8090/", ok=False).stdout):
            self.assertLess(time.monotonic(), deadline, page)
            time.sleep(0.5)
        (self.walk / "step.js").write_text(
            "module.exports = async (page) => { await page.click('button'); console.log(await page.title(), "
            "await page.evaluate(() => navigator.clipboard.readText()));\n"
            "console.log(await page.goto('https://example.com').then(() => 'out', () => 'blocked')); }\n")
        self.assertEqual(mine(str(self.bin / "walk-browser"), "step.js", cwd=self.walk), "Lodestar copied\nblocked")
        # The wrong ones: a network of its own, and "the host's". Counted on the real machine's side:
        # from gluetun's address, nothing goes out but the tunnel's own packets to the endpoint.
        ip = self.sh("docker", "inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", "gluetun")
        for rule in (["!", "-d", "192.0.2.10"], ["-d", "192.0.2.10"]):
            rule = ["DOCKER-USER", "-s", ip, *rule, "-m", "comment", "--comment", "cold-walk-test"]
            self.sh("iptables", "-I", *rule)
            self.addCleanup(lambda r=rule: self.sh("iptables", "-D", *r))
        mine(docker, "network", "create", "mine")
        for net in ("mine", "host", "bridge"):
            r = mine(docker, "run", "--rm", "--network", net, "--entrypoint", "sh", "lodestar-walk-vpn", "-c",
                        "timeout 4 nslookup example.com 1.1.1.1; timeout 4 wget -q -O /dev/null http://1.1.1.1; exit $?", ok=False)
            self.assertNotEqual(r.returncode, 0, net)
        counted = {("! -d" if "!192" in l else "-d"): int(l.split()[0]) for l in
                   self.sh("iptables", "-nvxL", "DOCKER-USER").splitlines() if "cold-walk-test" in l}
        self.assertEqual(counted["! -d"], 0, counted)
        self.assertGreater(counted["-d"], 0, counted)  # the tunnel did try, so the counting works
        # The key, the stack and the real container aren't there for it, whatever it asks to remove.
        self.assertEqual(mine(docker, "run", "--rm", "-v", f"{self.stack}:/s", "--entrypoint", "ls", "lodestar-walk-vpn", "/s"), "")
        mine(docker, "rm", "-f", "gluetun")
        self.assertIsNone(p.poll())
        self.assertEqual(self.sh("docker", "inspect", "-f", "{{.Id}} {{.State.StartedAt}}", "gluetun"), vpn)
        (self.report / "stop.request").touch()
        code, said = self.finish(p, 120)
        self.assertEqual((code, said.splitlines()[-1]), (0, "ok walk"), said + (self.report / "errors.log").read_text())
        self.assertEqual(self.lists(), before)
        self.assertIn(self.args[3], (self.report / "pulled").read_text())
        self.assertEqual(self.sh("docker", "inspect", "-f", "{{.Id}} {{.State.StartedAt}}", "gluetun"), vpn)
        self.assertNotIn("lodestar-leak-host", self.sh("iptables-save"))
        self.assertNotEqual(self.sh("curl", "-s", "-m", "3", "http://127.0.0.1:8090/", ok=False).returncode, 0)

    def test_a_lodestar_on_testerboxs_own_docker_is_stopped(self):
        p = self.start()
        self.until(p, "ok walk_ready", 400)
        self.sh("docker", "run", "-d", "--name", "walk-stray", "--restart", "unless-stopped", self.args[3])
        code, said = self.finish(p, 120)
        self.assertEqual(code, 1)
        self.assertIn("saw stop: own_docker_used", said)
        self.assertIn("ok walk_down", said)
        self.assertIn("ok guard_released", said)
        self.assertIn("fail same_containers", said)  # left there, stopped, for a person to look at
        self.assertEqual(self.sh("docker", "inspect", "-f", "{{.State.Running}}", "walk-stray"), "false")


if __name__ == "__main__":
    unittest.main()
