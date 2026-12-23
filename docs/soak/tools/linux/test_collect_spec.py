"""CR-COL-3 tests for collect.py's CR-SPEC run kinds (ab, comb, comparator).

Virtual clock, fake HTTP server, fake Docker API, fake /proc and fake APIs, as in
test_collect.py. Each run is then judged by ../analyze_cr.py, so the collector and
the analyzer are tested against each other.
"""

import json
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))

import analyze_cr  # noqa: E402
import analyze_cr0  # noqa: E402
import collect  # noqa: E402
import test_analyze_cr  # noqa: E402
from test_collect import (COMMIT, CONTAINER_ID, SECRETS, Base, FakeDocker,  # noqa: E402
                          args_for, fixed_volumes, write_cgroup)

PUBLIC_IP = "198.51.100.7"
PASSWORD = "rehearsal-password-1"
PAGE = "5e55" * 16
COOKIE = "lodestar_session=1796187443.8907f1dc60c36216df36d03130d7806c"
CHRONY = "Reference ID    : C0A80001\nSystem time     : 0.000012345 seconds fast of NTP time\nLeap status     : Normal\n"


class SpecDocker(FakeDocker):
    """The fake Docker API with the Lodestar image's environment, mounts and exec."""

    def __init__(self, env=None, mounts=None, count=lambda: 0, **kw):
        super().__init__(**kw)
        self.container["Config"]["Env"] = env if env is not None else [
            "LODESTAR_DATA_DIR=/data", "LODESTAR_DHT_WITNESS_DIR=/witness", "LODESTAR_DHT_SAFE_RESTART=true",
            "LODESTAR_DHT_UTP=true", "LODESTAR_SETUP_TOKEN=s3cr3t-token"]
        self.container["Mounts"] = mounts if mounts is not None else [
            {"Destination": "/data", "Type": "volume", "Source": "/mnt/user/appdata/lodestar"},
            {"Destination": "/witness", "Type": "bind", "Source": "/mnt/user/appdata/witness"}]
        self.count, self.execs = count, []

    config_status = 404  # HEAD /containers/{id}/archive: no config.toml

    def request(self, method, path, timeout=None, body=None, raw=False):
        self.calls.append((method, path))
        return self.config_status, None

    def get(self, path):
        if path.startswith("/exec/"):
            return 200, {"ExitCode": 0 if self.count() is not None else 1}
        return super().get(path)

    def post_json(self, path, body, timeout=None):
        self.calls.append(("POST", path))
        self.execs.append(body)
        return 201, {"Id": "e1"}

    def post_raw(self, path, body, timeout=None):
        self.calls.append(("POST", path))
        value = self.count()
        payload = f"{value if value is not None else 'ERROR'}\n".encode()
        return 200, bytes([1, 0, 0, 0]) + len(payload).to_bytes(4, "big") + payload


class FakeAPI:
    """The settings and Insights APIs behind a login."""

    page = PAGE  # None: a Lodestar from before 0.6.1

    def __init__(self, intensity="balanced", imports=0, system=None):
        self.intensity, self.imports, self.calls, self.expire = intensity, imports, [], False
        # GET /system, abridged: the build block as the shipped binary reports it.
        self.system = system if system is not None else {
            "build": {"commit": "d" * 40, "date": 1792677600, "rustc": "rustc 1.92.0",
                      "target": "x86_64-unknown-linux-musl", "ui_build_id": "1792677600"},
            "version": "0.5.1-rc.4", "host": {"time_zone": "Europe/Berlin"}}

    def __call__(self, method, url, body, cookie):
        self.calls.append((method, url.split("/api/v1", 1)[1], cookie))
        if url.endswith("/login"):
            ok = body == {"password": PASSWORD}
            answer = {"ok": True, "page_value": self.page} if self.page else {"ok": True}
            return (200, {"set-cookie": COOKIE + "; HttpOnly; Path=/"}, json.dumps(answer).encode()) \
                if ok else (401, {}, b"")
        if cookie != COOKIE or getattr(cookie, "page", None) != self.page or self.expire:
            self.expire = False
            return 401, {}, b""
        if "/settings/crawler" in url:
            return 200, {}, json.dumps({"fields": {
                "intensity": {"value": self.intensity, "source": "default"},
                "paused": {"value": False, "source": "default"}}, "restart_required": []}).encode()
        if url.endswith("/system"):
            return (200, {}, json.dumps(self.system).encode()) if self.system != 404 else (404, {}, b"")
        if "/insights/events" in url:
            notes = [{"at": 1, "kind": "import_finished", "text": "", "import": {"job": 3, "source": "magnetico"}}] \
                * self.imports
            return 200, {}, json.dumps({"annotations": [{"kind": "restart"}] + notes, "paused": [],
                                        "truncated": False}).encode()
        return 404, {}, b""


def gate_metrics(clock, first_off=False, utp=True):
    """A Lodestar /metrics body with CR-0's required series and the gate series."""
    sim = test_analyze_cr.Sim(switches={"utp": utp})
    start = int(clock.base.timestamp()) - 2

    def render(t):
        sim.first_off = first_off and t < 10  # the DHT's pre-report default, at the first scrape only
        lines = [l for l in sim.snapshot(t, 0) if not l.startswith("lodestar_start_time_seconds")]
        names = {l.split("{")[0].split(" ")[0] for l in lines}
        for name in collect.REQUIRED:
            if f"lodestar_{name}" not in names:
                value = start if name == "start_time_seconds" else int(t) if name.endswith("_total") else 0
                lines.append(f"lodestar_{name} {value}")
        lines += ['lodestar_peer_seen{addr="203.0.113.9:6881"} 1',
                  'lodestar_torrent_info{name="Ubuntu 24.04 ISO"} 1']
        return 200, ("\n".join(lines) + "\n").encode()
    return render


def write_net(root, pid=4242):
    net = Path(root) / str(pid) / "net"
    net.mkdir(parents=True, exist_ok=True)
    (net / "dev").write_text(
        "Inter-|   Receive                            |  Transmit\n"
        " face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n"
        "    lo: 999 9 0 0 0 0 0 0 999 9 0 0 0 0 0 0\n"
        "  eth0: 5000 50 0 0 0 0 0 0 4000 40 0 0 0 0 0 0\n")
    (net / "sockstat").write_text("sockets: used 37\nTCP: inuse 12 orphan 0 tw 1 alloc 14 mem 2\nUDP: inuse 3 mem 1\n")


class SpecBase(Base):
    def spec_args(self, kind="ab", *extra, **kw):
        password = self.tmp / "password"
        password.write_text(PASSWORD + "\n")
        password.chmod(0o600)
        argv = ["--run-kind", kind, "--warmup-minutes", "2", "--baseline-hours", "2", "--hour-seconds", "300",
                "--password-file", str(password), "--spec-commit", COMMIT, "--ip-echo-url", "http://127.0.0.1:9/",
                "--checklist", "auto_update=excluded", "--next-run", "auto_update=2026-11-10T03:00:00Z",
                "--checklist", "backup=excluded", "--next-run", "backup=2026-11-09T03:00:00Z"]
        if kind == "ab":
            argv += ["--treatment", kw.pop("treatment", "utp")]
        return argv + list(extra)

    def spec_run(self, kind="ab", *extra, docker=None, api=None, ip=None, first_off=False, utp=True, **kw):
        write_cgroup(self.cgroup)
        write_net(self.tmp / "proc")
        self.api = docker or SpecDocker()
        self.fake_api = api or FakeAPI()
        self.lodestar.metrics = gate_metrics(self.clock, first_off=first_off, utp=utp)
        instance = collect.DockerInstance(self.api, "lodestar", self.cgroup, clock=self.clock.clock,
                                          sleep=self.clock.sleep, proc_root=self.tmp / "proc")
        args = args_for(self.root, "--url", self.lodestar.url, *self.spec_args(kind, *extra, **kw))
        c = collect.Collector(args, instance, clock=self.clock.clock, sleep=self.clock.sleep, now=self.clock.now,
                              volumes=fixed_volumes(), ip_lookup=ip or (lambda url: PUBLIC_IP),
                              api_call=self.fake_api, run_command=lambda argv: CHRONY if argv[0] == "chronyc" else None)
        return c, c.run()

    def run_doc(self):
        return json.loads((self.root / "run.json").read_text())


class SpecRunTests(SpecBase):
    def test_ab_run_records_section_8_and_the_analyzer_finds_it_valid(self):
        c, rc = self.spec_run()
        self.assertEqual(rc, 0, self.result()["reason"])
        run = self.run_doc()
        self.assertEqual(run["settings"]["run_kind"], "ab")
        self.assertEqual(run["settings"]["treatment"], "utp")
        config = run["config"]
        self.assertTrue(config["switches"]["utp"] and config["switches"]["safe_restart"])
        self.assertEqual(config["switch_sources"]["coordinated_admission"], "default")
        self.assertEqual(config["witness"], {"configured": True, "host_mounted": True, "outside_data_dir": True})
        self.assertEqual(config["settings_api"]["intensity"], "balanced")
        self.assertEqual(run["clock"]["ntp_start"], {"source": "chronyc", "synchronized": True,
                                                     "offset_seconds": 0.000012345})
        self.assertEqual(run["checklist"]["backup"]["next_run_utc"], "2026-11-09T03:00:00Z")
        rows = self.rows()
        self.assertEqual(rows[0]["public_ip"], "reference")
        marks = [r for r in rows if r.get("boundary")]
        self.assertEqual(sum(len(r["boundary"]) for r in marks), 3)  # t_s, one hour boundary, the end
        self.assertTrue(all(r["public_ip"] == "unchanged" and "imports" in r["api"] for r in marks))
        self.assertEqual(rows[0]["net"], {"rx_bytes": 5000, "tx_bytes": 4000, "rx_packets": 50, "tx_packets": 40,
                                          "sockets_used": 37, "tcp_inuse": 12, "udp_inuse": 3})
        self.assertEqual(rows[0]["suppression_reason"], "resumed")
        prom = (self.root / "metrics" / "00003.prom").read_text()
        for line in ('discovery_to_searchable_seconds_bucket{le="+Inf"}', 'searchable_new_total{origin="network"}',
                     "discovery_to_searchable_dropped_total", 'fetch_family_attempts_total{family="ipv6"}',
                     'fetch_attempts_total{transport="utp"}', "dht_utp_in_total", "utp_retransmits_total"):
            self.assertIn("lodestar_" + line, prom)
        report = analyze_cr.analyze_segment(self.root)
        self.assertEqual(report["verdict"], "valid", [c for c in report["checks"] if not c["ok"]])
        self.assertEqual(report["window_hours"], 2)

    def test_a_spec_run_has_no_screen(self):
        """X-soak-screen is for CR-0 runs; a CR-SPEC run's evidence is unchanged."""
        self.spec_run()
        self.assertNotIn("screen_thresholds_sha256", self.run_doc())
        self.assertFalse((self.root / "screen.json").exists())
        self.assertFalse((self.root / "screen-thresholds.json").exists())
        self.assertNotIn("screen", (self.root / "events.log").read_text())

    def test_status_shows_no_counts_while_the_window_is_open(self):
        self.spec_run()
        status_rows = []
        original = collect.save_json

        def spy(value, path):
            if path.name == "status.json" and value.get("state") == "running":
                status_rows.append(value["latest"])
            return original(value, path)
        self.root = self.tmp / "run2"
        self.clock.t = 0
        with unittest.mock.patch.object(collect, "save_json", spy):
            self.spec_run()
        self.assertTrue(status_rows)
        for latest in status_rows:
            self.assertNotIn("values", latest)
            self.assertNotIn("net", latest)
            self.assertIn("window", latest)

    def test_evidence_keeps_no_address_password_cookie_or_path(self):
        self.spec_run()
        for path in self.root.rglob("*"):
            if not path.is_file() or path.name == "collector.py":
                continue
            text = path.read_text()
            for secret in SECRETS + (PUBLIC_IP, PASSWORD, COOKIE.split("=")[1], PAGE, "/witness", "/data",
                                     "/mnt/user", "magnetico", "LODESTAR_SETUP_TOKEN"):
                self.assertNotIn(secret, text, f"{secret!r} leaked into {path.name}")

    def test_pre_report_default_does_not_open_the_window_early(self):
        c, rc = self.spec_run(first_off=True)
        self.assertEqual(rc, 0)
        rows = self.rows()
        self.assertEqual(rows[0]["suppression_reason"], "off")
        self.assertNotIn("boundary", rows[0])
        report = analyze_cr.analyze_segment(self.root)
        self.assertEqual(report["verdict"], "valid", [c for c in report["checks"] if not c["ok"]])
        self.assertEqual(report["timeline"]["t_open_elapsed"], rows[1]["elapsed_seconds"])

    def test_imports_and_a_changed_public_ip_reach_the_verdict(self):
        addresses = iter([PUBLIC_IP] * 2 + ["192.0.2.1"] * 100)
        self.spec_run(api=FakeAPI(imports=1), ip=lambda url: next(addresses))
        report = analyze_cr.analyze_segment(self.root)
        failed = {c["check"] for c in report["checks"] if not c["ok"]}
        self.assertIn("no_import_job", failed)
        self.assertIn("public_ip_unchanged", failed)
        self.assertNotIn("192.0.2.1", (self.root / "samples.jsonl").read_text())

    def test_a_failed_ip_check_is_retried_within_the_boundary_tolerance(self):
        answers = iter([PUBLIC_IP, PUBLIC_IP, OSError("down")] + [PUBLIC_IP] * 100)

        def lookup(url):
            answer = next(answers)
            if isinstance(answer, Exception):
                raise answer
            return answer
        self.spec_run(ip=lookup, **{})
        rows = self.rows()
        statuses = [r.get("public_ip") for r in rows if "public_ip" in r]
        self.assertIn("failed", statuses)
        failed_at = next(i for i, r in enumerate(rows) if r.get("public_ip") == "failed")
        self.assertEqual(rows[failed_at + 1]["public_ip"], "unchanged")

    def test_run_json_records_the_build_target_only(self):
        # X-mimalloc-docs: the analyzer reads who serves C's malloc from it.
        self.spec_run()
        run = self.run_doc()
        self.assertEqual(run["build_target"], "x86_64-unknown-linux-musl")
        text = (self.root / "run.json").read_text()
        for private in ("Europe/Berlin", "d" * 40, "rustc 1.92.0", "0.5.1-rc.4"):
            self.assertNotIn(private, text)
        self.assertEqual(analyze_cr0.c_allocator(run)["c_allocator"], "mimalloc")

    def test_the_target_pattern_matches_the_analyzers(self):
        self.assertEqual(collect.TARGET.pattern, analyze_cr0.TARGET.pattern)

    def test_build_target_absent_when_the_system_api_fails_or_is_malformed(self):
        # A failed read is noted (the last case); a malformed answer is just absent.
        for system in ({"build": {"target": "x86_64 unknown; rm -rf"}}, {"build": "musl"}, {"version": "x"}, 404):
            self.setUp()
            self.spec_run(api=FakeAPI(system=system))
            run = self.run_doc()
            self.assertNotIn("build_target", run, system)
            self.assertIsNone(analyze_cr0.c_allocator(run)["c_allocator"])
        events = (self.root / "events.log").read_text()
        self.assertIn("system API unavailable at start: build target retried on later samples", events)
        self.assertNotIn("build target recorded", events)  # 404 throughout: never recorded

    def test_build_target_is_retried_until_the_api_answers(self):
        api = FakeAPI()
        down = {"n": 0}

        def slow(method, url, body, cookie):
            if url.endswith("/system") and down["n"] < 3:
                down["n"] += 1
                return 503, {}, b""
            return api(method, url, body, cookie)
        self.spec_run(api=slow)
        self.assertEqual(self.run_doc()["build_target"], "x86_64-unknown-linux-musl")
        self.assertEqual(down["n"], 3)
        # Once it has answered, /system isn't asked again.
        self.assertEqual(sum(1 for _, path, _ in api.calls if path == "/system"), 1)
        self.assertIn("build target recorded at elapsed", (self.root / "events.log").read_text())

    def cr0_run(self, *extra, api=None):
        write_cgroup(self.cgroup)
        self.api = FakeDocker()
        instance = collect.DockerInstance(self.api, "lodestar", self.cgroup, clock=self.clock.clock,
                                          sleep=self.clock.sleep)
        args = args_for(self.root, "--url", self.lodestar.url, *extra)
        c = collect.Collector(args, instance, clock=self.clock.clock, sleep=self.clock.sleep, now=self.clock.now,
                              volumes=fixed_volumes(), api_call=api)
        return c.run()

    def test_cr0_run_records_the_build_target_only_when_it_logs_in(self):
        # A CR-0 run (r5's kind) logs in only when given --password-file.
        password = self.tmp / "password"
        password.write_text(PASSWORD + "\n")
        password.chmod(0o600)
        api = FakeAPI()
        self.assertEqual(self.cr0_run("--password-file", str(password), api=api), 0, self.result()["reason"])
        self.assertEqual(self.run_doc()["build_target"], "x86_64-unknown-linux-musl")
        self.assertEqual(sum(1 for _, path, _ in api.calls if path == "/login"), 1)
        self.setUp()
        api = FakeAPI()
        self.assertEqual(self.cr0_run(api=api), 0, self.result()["reason"])
        self.assertNotIn("build_target", self.run_doc())
        self.assertEqual(api.calls, [])  # no password, no login, no call

    def test_cr0_password_file_gets_the_same_guards(self):
        password = self.tmp / "password"
        password.write_text(PASSWORD + "\n")
        password.chmod(0o644)
        with self.assertRaises(SystemExit) as caught:
            self.cr0_run("--password-file", str(password), api=FakeAPI())
        self.assertIn("chmod 600", str(caught.exception))
        password.chmod(0o600)
        with self.assertRaises(SystemExit) as caught:
            self.cr0_run("--password-file", str(self.tmp / "missing"), api=FakeAPI())
        self.assertIn("readable file", str(caught.exception))

    def test_settings_session_is_renewed_after_a_401(self):
        api = FakeAPI()
        self.spec_run(api=api)
        logins = sum(1 for m, path, _ in api.calls if path == "/login")
        self.assertEqual(logins, 1)
        api.expire = True
        session = collect.LodestarAPI(self.lodestar.url, self.tmp / "password", api)
        session.cookie = collect.SessionCookie(COOKIE, json.dumps({"page_value": PAGE}))
        self.assertEqual(session.settings()["intensity"], "balanced")
        self.assertEqual([p for _, p, _ in api.calls[-3:]], ["/settings/crawler", "/login", "/settings/crawler"])

    def test_a_session_works_with_a_page_value_and_without_one(self):
        password = self.tmp / "password"
        password.write_text(PASSWORD)
        for page in (PAGE, None):
            api = FakeAPI()
            api.page = page
            session = collect.LodestarAPI(self.lodestar.url, password, api)
            for _ in range(2):
                self.assertEqual(session.settings()["intensity"], "balanced", page)
            self.assertEqual(sum(1 for _, path, _ in api.calls if path == "/login"), 1, page)
        # A login answer that isn't what it should be is an older server's.
        for body in (b"", b"[]", b"<html>", b'{"ok":true}', b'{"page_value":7}', b'{"page_value":"a\\nb"}'):
            self.assertIsNone(collect.SessionCookie(COOKIE, body).page, body)

    def test_the_request_carries_the_cookie_and_the_page_value(self):
        for page in (PAGE, None):
            sent = []

            class Opener:
                def open(self, request, timeout):
                    sent.append(request)
                    raise OSError("sent")

            cookie = collect.SessionCookie(COOKIE, json.dumps({"page_value": page}))
            with unittest.mock.patch.object(collect, "OPENER", Opener()), self.assertRaises(OSError):
                collect.api_request("GET", "http://127.0.0.1/api/v1/system", None, cookie)
            self.assertEqual(sent[0].get_header("Cookie"), COOKIE)
            self.assertEqual(sent[0].get_header("X-lodestar-page"), page)

    def test_settings_identity_is_retried_until_the_api_answers(self):
        api = FakeAPI()
        down = {"n": 0}

        def flaky(method, url, body, cookie):
            if "/settings/" in url and down["n"] < 2:
                down["n"] += 1
                return 503, {}, b""
            return api(method, url, body, cookie)
        self.spec_run(api=flaky)
        settings = self.run_doc()["config"]["settings_api"]
        self.assertEqual(settings["intensity"], "balanced")
        self.assertIn("read_at_elapsed", settings)
        report = analyze_cr.analyze_segment(self.root)
        self.assertEqual(report["verdict"], "valid", [c for c in report["checks"] if not c["ok"]])

    def test_comparator_counts_by_a_read_only_query(self):
        counter = {"n": -1}

        def count():
            counter["n"] += 1
            return counter["n"] * 40
        docker = SpecDocker(env=[], mounts=[], count=count)
        c, rc = self.spec_run("comparator", "--postgres-container", "bitmagnet-postgres", docker=docker)
        self.assertEqual(rc, 0, self.result()["reason"])
        body = docker.execs[0]
        self.assertEqual(body["Cmd"][-1], collect.COMPARATOR_QUERY)
        self.assertIn("default_transaction_read_only=on", body["Env"][0])
        run = self.run_doc()
        self.assertEqual(run["comparator"]["query"], collect.COMPARATOR_QUERY)
        self.assertNotIn("config", run)
        report = analyze_cr.analyze_segment(self.root)
        self.assertEqual(report["verdict"], "valid", [c for c in report["checks"] if not c["ok"]])
        self.assertGreater(report["numerator"]["window"]["mean_per_min"], 0)

    def test_note_command_stamps_utc_and_elapsed(self):
        self.spec_run()
        origin = self.run_doc()["clock"]["monotonic_origin"]
        boot = self.tmp / "boot_id"
        boot.write_text((self.run_doc()["clock"]["boot_id"] or "") + "\n")
        rc = collect.note_command(["--root", str(self.root), "--category", "array_operation", "--text", "parity"],
                                  now=self.clock.now, clock=lambda: origin + 1234.56, boot_id_path=boot)
        self.assertEqual(rc, 0)
        entry = json.loads((self.root / "activity.jsonl").read_text())
        self.assertEqual(entry["category"], "array_operation")
        self.assertEqual(entry["elapsed_seconds"], 1234.6)
        self.assertTrue(entry["collector_finished"])
        with self.assertRaises(SystemExit):
            collect.note_command(["--root", str(self.root), "--category", "cosmic_rays"])
        self.assertEqual(collect.note_command(["--root", str(self.tmp), "--category", "import"]), 2)


class SpecLaunchTests(SpecBase):
    def refused(self, kind="ab", *extra, **kw):
        write_cgroup(self.cgroup)
        instance = collect.DockerInstance(SpecDocker(), "lodestar", self.cgroup, clock=self.clock.clock,
                                          sleep=self.clock.sleep)
        args = args_for(self.root, "--url", self.lodestar.url, *self.spec_args(kind, *extra, **kw))
        with self.assertRaises(SystemExit) as caught:
            collect.Collector(args, instance, clock=self.clock.clock, sleep=self.clock.sleep, now=self.clock.now,
                              volumes=fixed_volumes()).prepare()
        return str(caught.exception)

    def test_spec_kinds_refuse_unsafe_or_incomplete_launches(self):
        self.assertIn("--treatment", self.refused("comb", "--treatment", "utp"))
        self.assertIn("checklist", self.refused("ab", "--checklist", "backup=maybe"))
        self.assertIn("--next-run", self.refused("ab", "--next-run", "auto_update=tomorrow"))
        self.assertIn("comparator", self.refused("comparator"))
        self.assertIn("https", self.refused("ab", "--ip-echo-url", "ftp://example.test/"))

    def prepare_with_checklist(self, *checklist):
        """Launches in docker mode with exactly this checklist (no default one)."""
        write_cgroup(self.cgroup)
        instance = collect.DockerInstance(SpecDocker(), "lodestar", self.cgroup, clock=self.clock.clock,
                                          sleep=self.clock.sleep)
        password = self.tmp / "password"
        password.write_text(PASSWORD + "\n")
        password.chmod(0o600)
        argv = ["--run-kind", "ab", "--treatment", "utp", "--warmup-minutes", "2", "--baseline-hours", "2",
                "--hour-seconds", "300", "--password-file", str(password), "--spec-commit", COMMIT,
                "--ip-echo-url", "http://127.0.0.1:9/", *checklist]
        args = args_for(self.root, "--url", self.lodestar.url, *argv)
        collect.Collector(args, instance, clock=self.clock.clock, sleep=self.clock.sleep, now=self.clock.now,
                          volumes=fixed_volumes()).prepare()

    def test_docker_refuses_not_applicable_items_at_launch(self):
        for item in collect.CHECKLIST_ITEMS:
            other = next(i for i in collect.CHECKLIST_ITEMS if i != item)
            with self.assertRaises(SystemExit) as caught:
                self.prepare_with_checklist("--checklist", f"{item}=not_applicable", "--checklist",
                                            f"{other}=excluded", "--next-run", f"{other}=2026-11-10T03:00:00Z")
            message = str(caught.exception)
            self.assertIn(f"{item}=not_applicable", message)
            self.assertIn(f"{item}=excluded", message)
            self.assertIn("--next-run", message)

    def test_docker_accepts_excluded_items_with_a_next_run(self):
        self.prepare_with_checklist(
            "--checklist", "auto_update=excluded", "--next-run", "auto_update=2026-11-10T03:00:00Z",
            "--checklist", "backup=excluded", "--next-run", "backup=2026-11-09T03:00:00Z")

    def test_docker_refuses_a_missing_item_or_an_excluded_item_without_a_next_run(self):
        full = ["--checklist", "backup=excluded", "--next-run", "backup=2026-11-09T03:00:00Z"]
        with self.assertRaises(SystemExit) as caught:
            self.prepare_with_checklist(*full)
        self.assertIn("missing auto_update", str(caught.exception))
        self.assertNotIn("not_applicable", str(caught.exception))
        with self.assertRaises(SystemExit) as caught:
            self.prepare_with_checklist()
        self.assertIn("missing auto_update", str(caught.exception))
        for item in collect.CHECKLIST_ITEMS:
            other = next(i for i in collect.CHECKLIST_ITEMS if i != item)
            with self.assertRaises(SystemExit) as caught:
                self.prepare_with_checklist("--checklist", f"{item}=excluded", "--checklist", f"{other}=excluded",
                                            "--next-run", f"{other}=2026-11-10T03:00:00Z")
            self.assertIn(f"{item}=excluded needs --next-run", str(caught.exception))

    def test_native_refuses_what_the_analyzer_requires_there_too(self):
        # The analyzer's host_checklist wants every item stated, and an excluded one with a next run, in
        # either mode; only not_applicable differs.
        both = collect.parse_checklist(["auto_update=not_applicable", "backup=not_applicable"], [])
        collect.check_checklist_complete("native", both)
        missing = collect.parse_checklist(["backup=not_applicable"], [])
        with self.assertRaises(SystemExit) as caught:
            collect.check_checklist_complete("native", missing)
        self.assertIn("missing auto_update", str(caught.exception))
        self.assertIn("auto_update=not_applicable", str(caught.exception))
        bare = collect.parse_checklist(["auto_update=excluded", "backup=not_applicable"], [])
        with self.assertRaises(SystemExit) as caught:
            collect.check_checklist_complete("native", bare)
        self.assertIn("auto_update=excluded needs --next-run", str(caught.exception))
        stamped = collect.parse_checklist(["auto_update=excluded", "backup=not_applicable"],
                                          ["auto_update=2026-11-10T03:00:00Z"])
        collect.check_checklist_complete("native", stamped)

    def test_native_still_accepts_not_applicable(self):
        checklist = collect.parse_checklist(["auto_update=not_applicable", "backup=not_applicable"], [])
        collect.check_docker_checklist("native", checklist)
        for item in collect.CHECKLIST_ITEMS:
            with self.assertRaises(SystemExit):
                collect.check_docker_checklist("docker", collect.parse_checklist([f"{item}=not_applicable"], []))

    def test_credentials_are_guarded(self):
        self.root = self.tmp / "public"
        self.assertIn("private", self.refused("ab", "--url", "http://8.8.8.8:8484"))
        self.root = self.tmp / "loose"
        write_cgroup(self.cgroup)
        args = args_for(self.root, "--url", self.lodestar.url, *self.spec_args("ab"))
        (self.tmp / "password").chmod(0o644)
        c = collect.Collector(args, collect.DockerInstance(SpecDocker(), "lodestar", self.cgroup),
                              volumes=fixed_volumes())
        with self.assertRaises(SystemExit) as caught:
            c.prepare()
        self.assertIn("chmod 600", str(caught.exception))

    def test_a_config_file_is_refused(self):
        docker = SpecDocker()
        docker.config_status = 200
        write_cgroup(self.cgroup)
        args = args_for(self.root, "--url", self.lodestar.url, *self.spec_args("ab"))
        c = collect.Collector(args, collect.DockerInstance(docker, "lodestar", self.cgroup), volumes=fixed_volumes())
        with self.assertRaises(SystemExit) as caught:
            c.prepare()
        self.assertIn("config.toml", str(caught.exception))
        self.assertIn(("HEAD", f"/containers/{CONTAINER_ID}/archive?path=%2Fdata%2Fconfig.toml"), docker.calls)
        docker = SpecDocker()
        docker.container["Config"]["Cmd"] = ["serve", "--config", "/etc/lodestar.toml"]
        instance = collect.DockerInstance(docker, "lodestar", self.cgroup)
        instance.attach()
        self.assertEqual(instance.config_file(), "present")

    def test_real_windows_are_fixed_outside_rehearsals(self):
        args = collect.resolve_defaults(collect.build_parser().parse_args(
            ["--mode", "docker", "--root", str(self.root), "--commit", COMMIT, "--run-kind", "ab"]))
        self.assertEqual((args.warmup_minutes, args.baseline_hours), (60, 6))
        args = collect.resolve_defaults(collect.build_parser().parse_args(
            ["--mode", "docker", "--root", str(self.root), "--commit", COMMIT, "--run-kind", "comb"]))
        self.assertEqual(args.baseline_hours, 24)
        argv = ["--mode", "docker", "--root", str(self.root), "--commit", COMMIT, "--run-kind", "ab",
                "--treatment", "utp", "--baseline-hours", "5", "--spec-commit", COMMIT,
                "--min-free-bytes", "3", "--warn-free-bytes", "2", "--stop-free-bytes", "1"]
        write_cgroup(self.cgroup)
        instance = collect.DockerInstance(SpecDocker(), "lodestar", self.cgroup)
        c = collect.Collector(collect.build_parser().parse_args(argv), instance, volumes=fixed_volumes())
        with self.assertRaises(SystemExit) as caught:
            c.prepare()
        self.assertIn("rehearsal", str(caught.exception))


class SpecUnitTests(unittest.TestCase):
    def test_sanitizer_validates_gate_labels_and_caps_series(self):
        text = "\n".join([
            'lodestar_discovery_to_searchable_seconds_bucket{le="+Inf"} 4',
            'lodestar_discovery_to_searchable_seconds_bucket{le="0.5"} 4',
            'lodestar_searchable_new_total{origin="203_0_113_9"} 1',
            'lodestar_searchable_new_total{origin="network",peer="x"} 1',
            'lodestar_fetch_admission_grants_total{class="interactive",kind="arrival"} 1',
            'lodestar_fetch_admission_grants_total{kind="arrival",class="interactive"} 2',
            'lodestar_dht_utp_in_total{family="ipv4"} 1',
            "lodestar_dht_utp_in_total 3"]) + "\n"
        kept = collect.sanitize_snapshot(text).splitlines()
        self.assertEqual(kept, ['lodestar_discovery_to_searchable_seconds_bucket{le="+Inf"} 4',
                                'lodestar_fetch_admission_grants_total{kind="arrival",class="interactive"} 2',
                                "lodestar_dht_utp_in_total 3"])
        flags = {}
        many = "\n".join(f'lodestar_fetch_failures_total{{kind="timed_out"}} {i}' for i in range(2)) + "\n" + "\n".join(
            f"lodestar_{name} 1" for name in sorted(collect.KEEP - set(collect.LABELLED)))
        with unittest.mock.patch.object(collect, "MAX_SERIES", 5):
            self.assertEqual(len(collect.sanitize_snapshot(many, flags).splitlines()), 5)
        self.assertEqual(flags, {"series_capped": True})

    def test_open_eligible(self):
        off0 = {"dht_sample_suppression_seconds": 0, "suppression_reason": "off"}
        self.assertFalse(collect.open_eligible(off0, 1))
        self.assertTrue(collect.open_eligible(off0, 6 * 3600))
        self.assertTrue(collect.open_eligible(dict(off0, suppression_reason="resumed"), 1))
        self.assertFalse(collect.open_eligible(dict(off0, dht_sample_suppression_seconds=5), 7 * 3600))

    def test_config_identity(self):
        env = {"LODESTAR_DHT_UTP": "true", "LODESTAR_DHT_ROUTE_BACKOFF": "yes", "LODESTAR_INTENSITY": "balanced",
               "LODESTAR_DHT_WITNESS_DIR": "/data/witness", "LODESTAR_DATA_DIR": "/data"}
        out = collect.config_identity(env, [{"destination": "/data", "type": "bind"}])
        self.assertTrue(out["switches"]["utp"])
        self.assertIsNone(out["switches"]["route_backoff"])  # unparsable: missing identity
        self.assertEqual(out["env_preset"], "balanced")
        self.assertEqual(out["witness"], {"configured": True, "host_mounted": True, "outside_data_dir": False})
        image_default = collect.config_identity({"LODESTAR_DHT_WITNESS_DIR": "/var/lib/lodestar-witness",
                                                 "LODESTAR_DATA_DIR": "/data"}, [{"destination": "/data", "type": "volume"}])
        self.assertFalse(image_default["witness"]["host_mounted"])
        native = collect.config_identity({"LODESTAR_DHT_WITNESS_DIR": "/srv/w", "LODESTAR_DATA_DIR": "/srv/data"})
        self.assertTrue(native["witness"]["outside_data_dir"])

    def test_ntp_sources(self):
        tds = {("timedatectl", "show", "-p", "NTPSynchronized", "--value"): "yes\n",
               ("timedatectl", "timesync-status"): "       Server: 192.0.2.1\n       Offset: -1.250ms\n"}
        out = collect.ntp_status(lambda argv: tds.get(tuple(argv)))
        self.assertEqual(out, {"source": "timedatectl", "synchronized": True, "offset_seconds": 0.00125})
        unsynced = collect.ntp_status(lambda argv: CHRONY.replace("Normal", "Not synchronised") if argv[0] == "chronyc" else None)
        self.assertFalse(unsynced["synchronized"])
        only_sync = collect.ntp_status(lambda argv: "yes\n" if argv[1] == "show" else None)
        self.assertIn(only_sync["source"], ("kernel", "timedatectl"))  # ntpd: the kernel's estimate if it has one
        fallback = collect.ntp_status(lambda argv: None)
        self.assertIn(fallback["source"], ("kernel", "unavailable"))

    def test_kernel_offset_is_the_larger_of_pll_offset_and_estimated_error(self):
        status = collect.kernel_ntp_status()
        self.assertIn(status["source"], ("kernel", "unavailable"))
        if status["synchronized"]:
            self.assertIsNotNone(status["offset_seconds"])
        else:
            self.assertIsNone(status["offset_seconds"])  # unsynchronised: no offset to trust

    def test_net_counters_absent_when_unreadable(self):
        self.assertIsNone(collect.net_counters("/nonexistent", 1))
        self.assertIsNone(collect.net_counters("/proc", 0))

    def test_demux_keeps_stdout_only(self):
        frame = lambda stream, data: bytes([stream, 0, 0, 0]) + len(data).to_bytes(4, "big") + data
        self.assertEqual(collect.demux_docker_stream(frame(2, b"warn") + frame(1, b"42\n")), b"42\n")

    def test_comparator_count_rejects_non_numbers(self):
        self.assertIsNone(collect.comparator_count(SpecDocker(count=lambda: None), "pg", "postgres", "bitmagnet"))
        self.assertEqual(collect.comparator_count(SpecDocker(count=lambda: 12), "pg", "postgres", "bitmagnet"), 12)


import unittest.mock  # noqa: E402

if __name__ == "__main__":
    unittest.main()
