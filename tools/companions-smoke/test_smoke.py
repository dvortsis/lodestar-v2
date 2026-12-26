#!/usr/bin/env python3
"""The smoke's own checks, against small stand-ins on this computer.

Run: python3 -I -m unittest discover -s tools/companions-smoke -p 'test_*.py' -v

What matters is that a check fails when it should. Standard library only.
"""
import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import lib  # noqa: E402
import smoke  # noqa: E402
import windows  # noqa: E402

SS = """LISTEN 0 512 127.0.0.1:9696 0.0.0.0:*
LISTEN 0 512 [::1]:9696 [::]:*
LISTEN 0 128 0.0.0.0:22 0.0.0.0:*
LISTEN 0 512 *:8080 *:*
LISTEN 0 512 [fe80::1%eth0]:8081 [::]:*
"""


class Parsers(unittest.TestCase):
    def test_the_newest_setup_token_is_read(self):
        journal = "enter setup token 0000-1111-2222-3333 address=x\nenter setup token 2714-7A68-74D0-73EA address=x\n"
        self.assertEqual(lib.setup_token(journal), "2714-7A68-74D0-73EA")
        self.assertIsNone(lib.setup_token("no setup token here"))

    def test_a_failed_start_is_told_from_a_refusal(self):
        self.assertTrue(lib.start_failed(409, "start_not_made"))
        self.assertTrue(lib.start_failed(500, "internal"))
        self.assertFalse(lib.start_failed(409, "downloads_not_writable"))

    def test_a_refusal_comes_with_the_lines_around_it(self):
        lines = [f"line {i}" for i in range(12)]
        lines[5] = "---> System.IO.IOException: Permission denied"
        lines[7] = "bind: Operation not permitted"
        self.assertEqual(lib.denied_around(lines), lines[2:11])
        self.assertEqual(lib.denied_around(lines, near=0), [lines[5], lines[7]])
        self.assertEqual(lib.denied_around([lines[5], "a", "b", lines[5]], near=1), [lines[5], "a"])
        self.assertEqual(lib.denied_around(["all is well"]), [])

    def test_the_services_own_mounts_are_read(self):
        info = (
            "75 74 254:0 / /var/lib ro,relatime shared:2 - ext4 /dev/vda rw\n"
            "122 120 254:0 /a /var/lib/private/lodestar rw,nosuid,noexec shared:4 - ext4 /dev/vda rw\n"
            "123 120 0:5 / /tmp rw - tmpfs none rw\n"
        )
        self.assertEqual(
            lib.state_mounts(info), ["/var/lib: ro,relatime", "/var/lib/private/lodestar: rw,nosuid,noexec"]
        )

    def test_windows_listeners_are_read_in_any_language(self):
        said = (
            "  Proto  Local Address          Foreign Address        State           PID\n"
            "  TCP    127.0.0.1:9696         0.0.0.0:0              LISTENING       41\n"
            "  TCP    [::1]:9696             [::]:0                 ABH\u00d6REN         41\n"
            "  TCP    0.0.0.0:8080           0.0.0.0:0              LISTENING       42\n"
            "  TCP    10.0.0.4:9696          10.0.0.9:50000         ESTABLISHED     41\n"
            "  UDP    0.0.0.0:9696           *:*                                    41\n"
        )
        self.assertEqual(lib.windows_listeners(said, 9696), ["127.0.0.1", "::1"])
        self.assertEqual(lib.windows_listeners(said, 8080), ["0.0.0.0"])
        self.assertEqual(lib.windows_listeners(said, 969), [])

    def test_the_temporary_password_is_read(self):
        said = "The WebUI administrator username is: admin\nA temporary password is provided for this session: aB3dE\n"
        self.assertEqual(lib.temporary_password(said), "aB3dE")
        self.assertIsNone(lib.temporary_password("Web UI: http://localhost:8080"))

    def test_only_this_computers_own_addresses_pass(self):
        self.assertEqual(lib.listeners(SS, 9696), ["127.0.0.1", "::1"])
        self.assertTrue(lib.loopback_only(lib.listeners(SS, 9696)))
        self.assertEqual(lib.listeners(SS, 8081), ["fe80::1"])
        for port in (22, 8080, 8081):
            self.assertFalse(lib.loopback_only(lib.listeners(SS, port)), port)
        # Nothing there is no pass either, and 969 isn't 9696.
        self.assertFalse(lib.loopback_only(lib.listeners(SS, 969)))

    def test_a_refused_download_is_told_from_other_failures(self):
        line = "companions.install_failed: x companion=prowlarr step={} reason={}".format
        for why in ("http_status", "timeout", "network"):
            self.assertTrue(lib.fetch_refused(f"{line('start', 'x')}\n{line('fetch', why)}\nother"), why)
        for why in ("download_mismatch", "download_too_large", "redirect_refused", "download_io"):
            self.assertFalse(lib.fetch_refused(line("fetch", why)), why)
        self.assertFalse(lib.fetch_refused(f"{line('fetch', 'timeout')}\n{line('start', 'timeout')}"))
        self.assertFalse(lib.fetch_refused("other"))

    def test_what_goes_in_the_report_is_scrubbed(self):
        said = lib.scrub("\x1b[31mat 192.0.2.7:80 and 2001:db8::1:2 with 2714-7A68-74D0-73EA key " + "a1" * 16)
        self.assertEqual(said, "at [address]:80 and [address] with [token] key [key]")
        for kept in ("2026-12-25T16:01:12.0016768Z  WARN x step=health", "on 127.0.0.1:9696 and 0.0.0.0, version 3.2.1.5871",
                     "System.UnauthorizedAccessException: Access to the path '/var/lib/private/lodestar/companions/prowlarr/home/x' is denied."):
            self.assertEqual(lib.scrub(kept), kept)

    def test_lodestars_own_reason_is_picked_out(self):
        reason = "2026-12-25T16:01:12Z  WARN companions.install_failed: Installing failed step=health reason=unhealthy"
        journal = "\n".join(["2026-12-25T16:01:12Z  INFO app.start: x", "2026-12-25T16:01:12Z  WARN auth.setup_token: 2714", reason])
        self.assertEqual(lib.told(journal), [reason])

    def test_refused_packets_are_counted(self):
        rules = """Chain OUTPUT (policy ACCEPT 9 packets, 900 bytes)
    pkts      bytes target     prot opt in     out     source               destination
       7      420 ACCEPT     6    --  *      !lo     0.0.0.0/0            0.0.0.0/0            tcp dpt:443
      12      720 REJECT     0    --  *      !lo     0.0.0.0/0            0.0.0.0/0            reject-with icmp-port-unreachable
"""
        self.assertEqual(lib.rejected(rules), 12)

    def test_lines_that_name_a_refusal(self):
        lines = ["started", "mkdir /srv: Read-only file system", "mkdir /srv: Read-only file system", "Permission denied"]
        self.assertEqual(lib.denied_lines(lines), [lines[1], lines[3]])

    def test_the_catalogue_and_the_notice_have_what_the_smoke_reads(self):
        k = smoke.Smoke(lib.Report(lambda _: None), None, None)
        self.assertEqual((k.port("qbittorrent"), k.port("prowlarr")), (8080, 9696))
        self.assertRegex(smoke.LEGAL.read_text(), r"NOTICE_VERSION: u32 = \d+")
        for companion in ("qbittorrent", "prowlarr"):
            pins = [a["pin"] for a in k.entries[companion]["native"]["artifacts"] if a["platform"] == "linux"]
            self.assertTrue(all(pins), companion)


class Reports(unittest.TestCase):
    def finished(self, r: lib.Report, said: list[str]) -> tuple[int, str, str]:
        """The exit code, the public part and the opened report."""
        with tempfile.TemporaryDirectory() as d:
            key, cert, summary = (Path(d) / n for n in ("k.pem", "c.pem", "s.md"))
            subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=test", "-days", "2",
                            "-keyout", key, "-out", cert], check=True, capture_output=True)
            code = r.finish(cert, summary)
            sealed = said[said.index("=== companions smoke report: begin ===") + 1]
            opened = subprocess.run(["openssl", "cms", "-decrypt", "-binary", "-inform", "PEM", "-inkey", key, "-recip", cert],
                                    input=sealed.encode(), check=True, capture_output=True).stdout.decode()
            said.remove(sealed)
            self.assertEqual(len(opened), lib.SEALED)
            return code, "\n".join(said) + summary.read_text(), opened.rstrip(" ")

    def test_a_failure_is_named_in_the_encrypted_report_only(self):
        said = []
        r = lib.Report(said.append, actions=True)
        r.hide("hunter2")
        r.check("the first check", True)
        r.check("the second check", False, "it said hunter2")
        r.note("a note", "to read")
        code, public, opened = self.finished(r, said)
        self.assertEqual(code, 1)
        self.assertEqual(said[0], "::add-mask::hunter2")
        self.assertEqual(public.count("hunter2"), 1)
        for word in ("first", "second", "note", "FAIL"):
            self.assertNotIn(word, public)
        self.assertEqual(opened, "Failed:\n[FAIL] the second check: it said [hidden]\n\nAll rows:\n"
                         "[ok] the first check\n[FAIL] the second check: it said [hidden]\n[note] a note: to read\n")

    def test_checks_that_all_held_are_named(self):
        said = []
        r = lib.Report(said.append)
        r.check("the first check", True, "302")
        r.check("the website check", True, private=True)
        r.note("a note", "to read")
        code, public, opened = self.finished(r, said)
        self.assertEqual(code, 0)
        self.assertNotIn("website", public)
        self.assertIn("and 1 more", public)
        self.assertIn("[ok] the website check", opened)
        self.assertIn("- the first check", public)
        self.assertNotIn("302", public)
        self.assertNotIn("a note", public)

    def test_a_download_that_is_refused_is_no_fault_of_the_program(self):
        said = []
        r, ran = lib.Report(said.append), []
        def refused():
            raise lib.CouldntRun("a download was refused")
        smoke.stages(r, [("one", refused), ("two", lambda: ran.append(2))])
        code, public, _ = self.finished(r, said)
        self.assertEqual((code, ran, r.failed()), (1, [], 0))
        self.assertIn("couldn't run to its end: a download was refused", public)

    def test_a_refused_download_hides_no_failure(self):
        r = lib.Report(lambda _: None)
        r.check("the first check", False)
        r.couldnt_run = "a download was refused"
        self.assertEqual(r.public(), ["The smoke didn't pass. What didn't hold is in the encrypted report only."])

    def test_a_value_is_masked_before_anything_else(self):
        code = "import sys; sys.path.insert(0, sys.argv[1]); import lib; lib.Report(actions=True).hide('hunter2'); sys.stdin.read()"
        with subprocess.Popen([sys.executable, "-I", "-c", code, str(Path(lib.__file__).parent)],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as p:
            # The child waits for its input to end, so a line kept back
            # never comes.
            late = threading.Timer(20, p.kill)
            late.start()
            self.assertEqual(p.stdout.readline(), "::add-mask::hunter2\n")
            late.cancel()
            p.stdin.close()

    def test_an_interrupt_is_told_in_the_report_only(self):
        r = lib.Report(lambda _: None)
        def interrupted():
            raise KeyboardInterrupt
        with mock.patch.object(smoke, "deaf"):  # the tests still hear one
            smoke.whole(r, [("one", interrupted)], lambda: None)
        self.assertEqual((r.failed(), len(r.public())), (1, 1))

    def test_what_cant_be_encrypted_isnt_printed(self):
        said = []
        r = lib.Report(said.append)
        r.check("the first check", False, "why")
        self.assertEqual(r.finish(Path("/nonexistent.pem")), 1)
        self.assertNotIn("first", "".join(said))
        self.assertIn("::error::The report couldn't be encrypted, so it isn't printed.", said)

    def test_the_report_comes_first_and_its_length_says_nothing(self):
        lengths = set()
        for checks in (1, 300):
            said, r = [], lib.Report(lambda x: said.append(x))
            for i in range(checks):
                r.check(f"check {i}", False, "why")
            # A summary that can't be written stops nothing.
            self.assertEqual(r.finish(smoke.CERTIFICATE, Path("/nonexistent/summary.md")), 1)
            self.assertEqual(said[0], "=== companions smoke report: begin ===")
            self.assertEqual(said[-1], "The smoke didn't pass. What didn't hold is in the encrypted report only.")
            lengths.add(len(said[1]))
        self.assertEqual(len(lengths), 1)

    def test_the_repositorys_certificate_can_be_encrypted_to(self):
        self.assertIsNotNone(lib.seal("x", smoke.CERTIFICATE))

    def test_a_stage_that_stops_leaves_the_next_to_run(self):
        r, ran = lib.Report(lambda _: None), []
        def broken():
            raise ValueError("odd")
        smoke.stages(r, [
            ("one", lambda: r.need("needed", False)), ("two", broken), ("three", lambda: ran.append(3))])
        self.assertEqual((ran, r.failed()), ([3], 2))

    def test_without_its_set_up_nothing_runs(self):
        r, ran = lib.Report(lambda _: None), []
        smoke.stages(r, [("set up", lambda: r.need("needed", False)), ("two", lambda: ran.append(2))])
        self.assertEqual((ran, r.failed()), ([], 1))


class Prowlarr(BaseHTTPRequestHandler):
    """Answers as `self.server.as_it` says Prowlarr is set."""

    def log_message(self, *args):
        pass

    def answer(self, status: int, body: bytes = b"") -> None:
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        it = self.server.as_it
        if it["broken"]:
            return self.answer(500)
        if self.path == "/api/v1/indexer" and self.headers.get("X-Api-Key") == "right":
            return self.answer(200, json.dumps(it["indexers"]).encode())
        if self.path == "/api/v2/app/preferences":
            return self.answer(200, json.dumps({"dht": False, "pex": False, "lsd": False} | it["preferences"]).encode())
        if self.path == "/api/v2/torrents/info":
            return self.answer(200, json.dumps(it["torrents"]).encode())
        if self.path.startswith("/api/"):
            return self.answer(401 if it["key"] else 200)
        if it["login"]:
            return self.answer(302)
        self.answer(200, b'{"apiKey":"k"}')


class Outside(unittest.TestCase):
    """The looks from outside, at one that's right and ones that aren't."""

    RIGHT = {"login": True, "key": True, "broken": False,
             "indexers": [], "preferences": {}, "torrents": [], "listens": ["127.0.0.1"]}

    def look(self, what, bind: str = "127.0.0.1", network: str | None = "127.0.0.2", **as_it) -> list[str]:
        """What fails. This computer's network address is played by another
        one of its own: a program that listens everywhere answers there."""
        server = ThreadingHTTPServer((bind, 0), Prowlarr)
        server.as_it = self.RIGHT | as_it
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        report, service = lib.Report(lambda _: None), mock.Mock()
        service.listening.return_value = server.as_it["listens"]
        k = smoke.Smoke(report, service, None)
        k.port = lambda _: server.server_port
        k.credential = lambda *_: "right"
        with mock.patch.object(smoke, "own_address", return_value="192.0.2.7" if network else None), \
                mock.patch.object(smoke, "connects", lambda _, port: lib.connects(network, port)):
            smoke.stages(report, [("one", lambda: what(k))])
        return [name for kind, name, _ in report.rows if kind == "FAIL"]

    def test_one_that_listens_here_only(self):
        here = lambda k: k.here_only("prowlarr")
        listens, answers = "prowlarr: its web page listens on this computer only", "prowlarr: nothing answers at this computer's network address"
        self.assertEqual(self.look(here), [])
        self.assertEqual(self.look(here, listens=["0.0.0.0"]), [listens])
        self.assertEqual(self.look(here, listens=[]), [listens])
        self.assertEqual(self.look(here, bind="0.0.0.0"), [answers])
        self.assertEqual(self.look(here, network=None), ["this computer has a network address to look from"])

    def test_one_with_no_indexer(self):
        none = lambda k: k.no_indexers()
        self.assertEqual(self.look(none), [])
        for wrong in ({"indexers": [{"id": 1}]}, {"broken": True}):
            self.assertEqual(self.look(none, **wrong), ["prowlarr: it has no indexer"], wrong)

    def test_a_quiet_qbittorrent(self):
        quiet = lambda k: k.quiet_qbittorrent(k.web("qbittorrent"), "now")
        self.assertEqual(self.look(quiet), [])
        for wrong in ({"preferences": {"dht": True}}, {"preferences": {"pex": True}}, {"preferences": {"lsd": True}},
                      {"preferences": {"dht": None}}, {"torrents": [{"hash": "x"}]}, {"broken": True}):
            self.assertEqual(self.look(quiet, **wrong), ["qbittorrent (now): no DHT, peer exchange, local discovery or torrent"], wrong)

    def test_one_that_asks_everyone(self):
        everyone = lambda k: k.asks_everyone("now")
        self.assertEqual(self.look(everyone), [])
        self.assertEqual(len(self.look(everyone, login=False)), 2)
        self.assertEqual(self.look(everyone, key=False), ["prowlarr: its API asks for a key, now"])

    def test_an_earlier_choice_has_to_be_gone(self):
        asks = "<Config><AuthenticationRequired>{}</AuthenticationRequired>{}</Config>".format
        hosts = "<AllowedHosts>{}</AllowedHosts>".format
        filled = hosts("127.0.0.1,localhost")
        for before, keeps, wrong in (
            (hosts(""), (), []), ("<AllowedHosts />", (), []), ("", (), []),
            (hosts(""), ("saved",), ["prowlarr: the earlier choice is gone"]),
            (hosts(""), ("settings",), ["prowlarr: its settings ask everyone again"]),
            (hosts(""), ("hosts",), ["prowlarr: the hosts filled in with it are gone"]),
        ):
            with tempfile.TemporaryDirectory() as d:
                folder = Path(d) / "prowlarr"
                (folder / "home").mkdir(parents=True)
                saved, settings = folder / "login.json", folder / "home/config.xml"
                settings.write_text(asks("Enabled", before))

                def start():
                    # What it starts on: as an earlier build left it.
                    self.assertEqual(json.loads(saved.read_text()), {"format": 1, "ask": "not_local"})
                    self.assertEqual(settings.read_text(), asks("DisabledForLocalAddresses", filled))
                    if "saved" not in keeps:
                        saved.unlink()
                    whom = "DisabledForLocalAddresses" if "settings" in keeps else "Enabled"
                    settings.write_text(asks(whom, filled if "hosts" in keeps else hosts("")))

                k = smoke.Smoke(lib.Report(lambda _: None), mock.Mock(companions=Path(d), start=start), None)
                for step in ("signed_in", "quiet", "healthy"):
                    setattr(k, step, lambda *_: None)
                k.ready = lambda _: True
                with mock.patch.object(smoke, "wait", lambda what, *_: what()):
                    k.chosen_before()
            self.assertEqual([n for kind, n, _ in k.report.rows if kind == "FAIL"], wrong)


class Fences(unittest.TestCase):
    def test_https_is_let_out_and_everything_else_refused(self):
        rules = []
        real, smoke.run = smoke.run, lambda *args: rules.append(args)
        self.addCleanup(setattr, smoke, "run", real)
        smoke.Fence().add("61184-65519")
        for tool in ("iptables", "ip6tables"):
            mine = [r for r in rules if r[0] == tool]
            # `-I` puts each first: the exception, set last, is met first.
            self.assertEqual([r[-1] for r in mine], ["REJECT", "ACCEPT"])
            self.assertIn("443", mine[1])
            self.assertTrue(all(r[2:7] == ("-I", "OUTPUT", "!", "-o", "lo") for r in mine))

    def test_no_rule_is_no_fence(self):
        self.assertFalse(smoke.Fence().stands())

    def test_it_covers_the_accounts_its_rules_are_for(self):
        fence = smoke.Fence()
        with mock.patch.object(smoke, "run"):
            fence.add("61184-65519")
            fence.add("999")
        for who, ok in ((["61184"], True), (["65519", "999"], True), (["61184", "0"], False), (["998"], False),
                        (["65520"], False), ([], False)):
            self.assertEqual(fence.covers(who), ok, who)

    def test_only_a_quiet_and_fenced_lodestar_passes(self):
        right = {"paused": True, "dht": None}
        for said, stands, covers, ok in (
            (right, True, True, True), (right, False, True, False), (right, True, False, False),
            ({"paused": False, "dht": None}, True, True, False), ({"paused": True, "dht": {}}, True, True, False),
            ({"paused": True}, True, True, False), ({}, True, True, False),
        ):
            api = lib.Lodestar("http://127.0.0.1:1", "p")
            api.call = lambda *_, said=said: lib.Answer(200, {}, json.dumps(said).encode())
            fence, service = mock.Mock(), mock.Mock()
            fence.stands.return_value, fence.covers.return_value, service.runs.return_value = stands, covers, ["1"]
            r = lib.Report(lambda _: None)
            smoke.stages(r, [("one", lambda: smoke.Smoke(r, service, api, fence).quiet("now"))])
            self.assertEqual(r.failed() == 0, ok, (said, stands, covers))


class Writes(BaseHTTPRequestHandler):
    """Takes a write as Lodestar does: JSON, and from its own page. Busy once."""

    def log_message(self, *args):
        pass

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        code = "fine" if self.headers.get("X-Lodestar-Page") else "reload_page"
        if self.headers.get("Content-Type") != "application/json":
            code = "unsupported_media_type"
        elif self.headers.get("Origin") != "http://" + self.headers["Host"]:
            code = "cross_origin"
        elif self.server.busy:
            self.server.busy, code = False, "busy"
        answer = json.dumps({"error": {"code": code}, "body": body.decode()}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(answer)))
        self.end_headers()
        self.wfile.write(answer)


class Watched(unittest.TestCase):
    def test_a_service_that_isnt_there_has_no_processes(self):
        with mock.patch.object(smoke, "members", return_value=[2**22 + 1]):
            self.assertEqual((smoke.processes("x"), smoke.accounts("x")), ({}, []))
        with mock.patch.object(smoke, "members", return_value=[os.getpid()]):
            self.assertIn("python", smoke.processes("x")[os.getpid()])
            self.assertEqual(smoke.accounts("x"), [str(os.getuid())])

    def test_a_look_that_fails_is_kept_and_the_next_is_made(self):
        class Odd:
            looks = 0

            def listening(self, port):
                return ["127.0.0.1"]

            def processes(self):
                self.looks += 1
                if self.looks < 3:
                    raise ValueError(f"the odd one, {self.looks}")
                return {7: "a program"}

        watching = smoke.Watching(Odd(), 1)
        with contextlib.redirect_stderr(io.StringIO()) as said:
            watching.start()
            self.assertTrue(lib.wait(lambda: watching.seen, 20, 0.05))
            watching.end()
        self.assertEqual((watching.fault, watching.seen), ("ValueError: the odd one, 1", {7: "a program"}))
        self.assertEqual(said.getvalue(), "")

    def test_a_thread_that_breaks_prints_nothing(self):
        code = ("import sys, threading; sys.path.insert(0, sys.argv[1]); import smoke; smoke.silent()\n"
                "t = threading.Thread(target=lambda: 1 / 0); t.start(); t.join(); print('on')")
        p = subprocess.run([sys.executable, "-I", "-c", code, str(Path(smoke.__file__).parent)], capture_output=True, text=True)
        self.assertEqual((p.stdout, p.stderr), ("on\n", ""))


class SignIn(BaseHTTPRequestHandler):
    """An app's form sign-in: `server.cookies` is what a right one is given."""

    def log_message(self, *args):
        pass

    def answer(self, status: int, *headers) -> None:
        self.send_response(status)
        for name, value in headers:
            self.send_header(name, value)
        if status != 204:
            self.send_header("Content-Length", "0")
        self.end_headers()

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"])).decode()
        if "password=right" not in body or "username=u" not in body:
            return self.answer(302, ("Location", "/login?returnUrl=%2Fsecret-place&loginFailed=true"))
        set_them = [("Set-Cookie", c) for c in self.server.cookies]
        if self.path == "/login":
            return self.answer(302, ("Location", "/"), *set_them)
        self.answer(204, *set_them)

    def do_GET(self):
        if self.path.endswith("/logs"):
            return self.answer(200)
        self.answer(200 if "S1D/value" in self.headers.get("Cookie", "") else 401)


class Own(unittest.TestCase):
    def test_what_a_program_says_is_heard_while_it_runs(self):
        with tempfile.TemporaryDirectory() as d:
            program = Path(d, "program")
            # Python too keeps its output to itself, unless it's a terminal.
            program.write_text(
                f"#!{sys.executable}\nimport time\n"
                "print('A temporary password is provided for this session: aB3dE')\n"
                "print('Another PASSWORD, in other words: xY9')\ntime.sleep(60)\n")
            program.chmod(0o755)
            mine = smoke.OwnQBittorrent(program, Path(d))
            try:
                self.assertEqual(lib.wait(mine.temporary, 20, 0.05), "aB3dE")
                self.assertTrue(lib.wait(lambda: len(mine.told()) == 2, 20, 0.05))
                told = "\n".join(mine.told())
                self.assertIn("for this session: [hidden]", told)
                self.assertNotIn("aB3dE", told)
                self.assertNotIn("xY9", told)
                logs = Path(d) / "qBittorrent/data/logs"
                logs.mkdir(parents=True)
                (logs / "qbittorrent.log").write_text("(N) 1 - qBittorrent started\n")
                self.assertEqual(mine.sign_ins(), 0)
                with open(logs / "qbittorrent.log", "a") as log:
                    log.write("(N) 2 - WebAPI login success. IP: ::ffff:127.0.0.1\n")
                self.assertEqual(mine.sign_ins(), 1)
            finally:
                mine.stop()


class SignIns(unittest.TestCase):
    ONE = "App=S1D/value; path=/; samesite=lax; httponly"

    def smoke(self, *cookies: str) -> smoke.Smoke:
        server = ThreadingHTTPServer(("127.0.0.1", 0), SignIn)
        server.cookies = cookies
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        base = f"http://127.0.0.1:{server.server_port}"

        class Api:
            def row(self, companion):
                return {"login": {"user": "u"}}

            def call(self, *args):
                return lib.Answer(200, {}, json.dumps({"lines": ["its own words"]}).encode())

        k = smoke.Smoke(lib.Report(lambda _: None), None, Api())
        k.port = lambda _: server.server_port
        k.credential = lambda *_: "right"
        self.assertEqual(k.web("prowlarr").base, base)
        return k

    def rows(self, k, kind: str) -> list[str]:
        return [f"{n}: {d}" if d else n for t, n, d in k.report.rows if t == kind]

    def test_a_sign_in_works_with_each_kind_of_cookie(self):
        for more in ("", "; expires=Sat, 02 Jan 2100 10:00:00 GMT", "; secure"):
            k = self.smoke(self.ONE + more)
            k.prowlarr_login()
            self.assertEqual(self.rows(k, "FAIL"), [], more)
            self.assertIsNotNone(k.qbittorrent_signs_in("right", "u", "now"))
            self.assertIsNone(k.qbittorrent_signs_in("wrong", "u"))
            self.assertIsNone(k.qbittorrent_signs_in("right", "admin"))
            self.assertEqual(self.rows(k, "note"), [], more)

    def test_one_that_fails_says_why_and_no_value(self):
        k = self.smoke("App=S1D-other; path=/elsewhere; httponly", "Two=2nd-one; path=/")
        k.prowlarr_login()
        self.assertEqual(len(self.rows(k, "FAIL")), 2)
        self.assertIsNone(k.qbittorrent_signs_in("right", "u", "now"))
        told = "\n".join(self.rows(k, "note"))
        for part in ("its answer: status 302", "its answer: status 204", "on to /", "cookie App: path=/elsewhere, httponly",
                     "cookies sent after it: Two", "its page after it: 401", "its last lines: its own words"):
            self.assertIn(part, told)
        for value in ("S1D", "2nd-one", "right"):
            self.assertNotIn(value, told)

    def test_a_refused_one_is_told_without_its_querys_values(self):
        r = self.smoke().web("prowlarr").send("POST", "/login", b"password=wrong")
        self.assertEqual(lib.sign_in_told(r), ["status 302", "on to /login with returnUrl, loginFailed", "no cookie"])


class Client(unittest.TestCase):
    def test_a_write_is_sent_as_lodestar_takes_it(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Writes)
        server.busy = False
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        api = lib.Lodestar(f"http://127.0.0.1:{server.server_port}", "p")
        self.assertEqual(api.call("POST", "/crawler/pause").json(), {"error": {"code": "fine"}, "body": ""})
        self.assertEqual(api.call("POST", "/x", {"a": 1}).json()["body"], '{"a": 1}')
        server.busy = True
        self.assertEqual(api.call("POST", "/x").code, "busy")
        server.busy = True
        self.assertEqual(api.when_free("POST", "/x").code, "fine")

    def test_a_refusal_is_known_by_its_code(self):
        a = lib.Answer(409, {}, json.dumps({"error": {"code": "busy"}}).encode())
        self.assertEqual(a.code, "busy")
        self.assertEqual(lib.Answer(502, {}, b"<html>").code, "502")
        self.assertEqual(lib.Answer(200, {}, b"[]").code, "200")

    def test_nothing_there_is_no_answer(self):
        with ThreadingHTTPServer(("127.0.0.1", 0), Prowlarr) as s:
            port = s.server_port
        self.assertIsNone(lib.Web(f"http://127.0.0.1:{port}").try_send("GET", "/"))



class Windows(unittest.TestCase):
    """The parts of windows.py that don't need Windows."""

    def test_the_fence_names_the_pinned_program(self):
        entries = {e["id"]: e for e in json.loads(smoke.CATALOGUE.read_text(encoding="utf-8"))["entries"]}
        path = windows.prowlarr_program(entries)
        version = path.relative_to(windows.Service.companions / "prowlarr").parts[0]
        pins = [a["pin"]["version"] for a in entries["prowlarr"]["native"]["artifacts"] if a["platform"] == "windows"]
        self.assertEqual([version], pins)
        self.assertEqual(path.name, "Prowlarr.exe")

    def test_the_fence_stands_only_with_the_firewall_on_and_every_rule(self):
        fence = windows.Fence([Path("a.exe"), Path("b.exe")])
        for off, held, stands in (("0", "4", True), ("1", "4", False), ("0", "3", False), ("0", "", False)):
            with mock.patch.object(windows, "powershell", side_effect=[off + "\n", held + "\n"]):
                self.assertEqual(fence.stands(), stands, (off, held))

    def test_the_fence_covers_the_programs_it_names(self):
        fence = windows.Fence([Path("C:/L/lodestar.exe"), Path("C:/D/Prowlarr.exe")])
        for runs, ok in ((["c:/l/LODESTAR.exe"], True), (["C:/L/lodestar.exe", "C:/D/Prowlarr.exe"], True),
                         (["C:/L/lodestar.exe", "C:/D/Prowlarr.Console.exe"], False), ([""], False), ([], False)):
            self.assertEqual(fence.covers(runs), ok, runs)

    def test_what_runs_is_lodestar_and_its_companions(self):
        said = ["C:\\L\\lodestar.exe\n", "41|NT SERVICE\\Lodestar|C:\\D\\Prowlarr.exe\n"]
        with mock.patch.object(windows, "powershell", side_effect=said):
            self.assertEqual(windows.Service().runs(), ["C:\\L\\lodestar.exe", "C:\\D\\Prowlarr.exe"])

    def test_the_fence_leaves_https_alone_open(self):
        with mock.patch.object(windows, "powershell") as ps:
            windows.Fence([Path("a.exe")]).up()
        rules = {c.args[3]: c.args[4] for c in ps.call_args_list}
        self.assertEqual(rules, {"TCP": "1-442,444-65535", "UDP": "Any"})
        self.assertTrue(all("-Action Block" in c.args[0] for c in ps.call_args_list))

    def test_an_install_without_a_sandbox_is_accepted_only_after_its_refusal(self):
        said = []

        class Api:
            password = "x"

            def call(self, method, path, body=None, timeout=60):
                if method == "GET":
                    pin = next(a["pin"] for a in k.entries["prowlarr"]["native"]["artifacts"] if a["platform"] == "windows")
                    offer = {"version": pin["version"], "sha256": pin["sha256"], "sandbox": {"level": "none", "reason": "no_safe_wrapper"}}
                    return lib.Answer(200, {}, json.dumps(offer).encode())
                said.append(dict(body))
                if body.get("accept_unsandboxed"):
                    return lib.Answer(200, {}, b"{}")
                return lib.Answer(409, {}, json.dumps({"error": {"code": refusal}}).encode())

        class Here(windows.Service):
            def journal(self):
                return ""

            def listening(self, port):
                return []

            def processes(self):
                return {}

        class Quiet:
            def refused(self):
                return 0

        for refusal, stops in (("unsandboxed_unconfirmed", False), ("busy", True)):
            said.clear()
            k = windows.Smoke(lib.Report(lambda _: None), Here(), Api(), Quiet())
            if stops:
                with self.assertRaises(lib.StageFailed):
                    k.install("prowlarr")
                self.assertEqual(len(said), 1)
            else:
                self.assertEqual(k.install("prowlarr").status, 200)
                self.assertEqual([b.get("accept_unsandboxed") for b in said], [None, True])


if __name__ == "__main__":
    unittest.main()
