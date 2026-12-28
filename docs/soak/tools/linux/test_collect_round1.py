"""X-cr-round1-collect: collect.py's round-1 arm (docs/plan/2026-11-27-revised-path-to-100.md
§5.2 items 1, 3, 4 and 11; the schema in docs/decisions/2026-11-27-X-cr-round1-gate.md).

Virtual clock, fake HTTP server, fake Docker API and fake APIs, as in test_collect_spec.py.
The crawler's metrics are test_gate_round's Round1Sim, which renders every §6.1 series, plus
the §5.1 switch gauge. The egress lookup is a fake: the real one joins the crawler's network
namespace (setns), which needs root, so the namespace step is tested on its own below with a
fake libc.
"""

import json
import os
import sys
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[3]
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))

import analyze_cr  # noqa: E402
import collect  # noqa: E402
import test_gate_round as gr  # noqa: E402
from test_collect import args_for, fixed_volumes, write_cgroup  # noqa: E402
from test_collect_spec import CHRONY, PASSWORD, PUBLIC_IP, FakeAPI, SpecBase, SpecDocker, write_net  # noqa: E402

ALL_ON = dict(gr.mk.ALL_ON, safe_restart=True)
ALL_OFF = dict(gr.mk.ALL_OFF, safe_restart=True)
EXIT_IP = {"B": "203.0.113.21", "A": "203.0.113.22", "C": "203.0.113.23"}
MACHINE_ID = "0123456789abcdef0123456789abcdef"
SALT = b"round-1 test salt, never real"
IMAGE = "sha256:" + "f" * 64  # test_collect's FakeDocker image digest
# Series Round1Sim renders without labels, which the collector's allowlist requires.
RELABEL = {"lodestar_fetch_admission_waits_total": '{kind="arrival"}',
           "lodestar_fetch_admission_wait_cancelled_total": '{reason="evicted"}',
           "lodestar_fetch_admission_refusals_total": '{reason="refused"}'}


def declaration(layout="L3"):
    """test_gate_round's declaration, on the fake Docker image's digest."""
    decl = json.loads(json.dumps(gr.mk.archive(layout)["declaration"]).replace(gr.mk.DIGEST, "lodestar@" + IMAGE))
    return analyze_cr.check_declaration(decl)


def env_for(switches):
    """A container environment that sets exactly these switches (name: bool)."""
    out = ["LODESTAR_DATA_DIR=/data", "LODESTAR_DHT_WITNESS_DIR=/witness"]
    return out + [f"{collect.SWITCH_ENV[k]}={'true' if v else 'false'}" for k, v in sorted(switches.items())]


def gauge_lines(gauge):
    return [f'lodestar_dht_switch{{switch="{k}"}} {int(v)}' for k, v in sorted(gauge.items())]


def round1_metrics(clock, sim, gauge=ALL_ON, start_offset=2):
    """A Lodestar /metrics body: Round1Sim's series, CR-0's required ones, and the gauge."""
    start = int(clock.base.timestamp()) - start_offset

    def render(t):
        lines = []
        for x in sim.snapshot(t, 1):
            name, _, value = x.partition(" ")
            if name in RELABEL:
                x = name + RELABEL[name] + " " + value
            if not x.startswith("lodestar_start_time_seconds"):
                lines.append(x)
        names = {x.split("{")[0].split(" ")[0] for x in lines}
        for name in collect.REQUIRED:
            if f"lodestar_{name}" not in names:
                value = start if name == "start_time_seconds" else int(t) if name.endswith("_total") else 0
                lines.append(f"lodestar_{name} {value}")
        if gauge is not None:
            lines += gauge_lines(gauge)
        lines.append('lodestar_peer_seen{addr="203.0.113.9:6881"} 1')
        return 200, ("\n".join(lines) + "\n").encode()
    return render


class Round1Base(SpecBase):
    arm, preset = "B", "balanced"

    def salt_file(self):
        path = self.tmp / "salt"
        path.write_bytes(SALT)
        path.chmod(0o600)
        return path

    def round1_args(self, *extra, arm=None, day=1, repeat=None, hours=2):
        arm = arm or self.arm
        argv = ["--round", "1", "--attempt", "r1-a1", "--day", str(day), "--arm", arm,
                "--identity-salt-file", str(self.salt_file()), "--run-id", f"r1-a1-d{day}-{arm}"]
        if repeat is not None:
            argv += ["--repeat", str(repeat)]
        return argv + list(extra)

    def round1_run(self, *extra, sim=None, gauge=ALL_ON, env=None, egress=None, api=None, hours=2, own=None,
                   hour_seconds=300, warmup=2, intensity=None, host_id=lambda: MACHINE_ID, **kw):
        write_cgroup(self.cgroup)
        write_net(self.tmp / "proc")
        self.sim = sim or gr.Round1Sim(arm=self.arm, preset=self.preset)
        self.lodestar.metrics = round1_metrics(self.clock, self.sim, gauge)
        docker = SpecDocker(env=env_for({"safe_restart": True}) if env is None else env)
        self.fake_api = api or FakeAPI(intensity=intensity or self.preset)
        instance = collect.DockerInstance(docker, "lodestar", self.cgroup, clock=self.clock.clock,
                                          sleep=self.clock.sleep, proc_root=self.tmp / "proc")
        argv = self.spec_args("comb", *self.round1_args(*extra, **kw))
        args = args_for(self.root, "--url", self.lodestar.url, *argv, intensity=intensity or self.preset)
        args.warmup_minutes, args.baseline_hours, args.hour_seconds = warmup, hours, hour_seconds
        lookups = []

        def lookup(pid):
            lookups.append(pid)
            return (egress or (lambda: EXIT_IP[self.arm]))()
        self.egress_lookups = lookups
        c = collect.Collector(args, instance, clock=self.clock.clock, sleep=self.clock.sleep, now=self.clock.now,
                              volumes=fixed_volumes(), ip_lookup=own or (lambda url: PUBLIC_IP), api_call=self.fake_api,
                              run_command=lambda argv: CHRONY if argv[0] == "chronyc" else None,
                              egress_lookup=lookup, host_id=host_id)
        return c, c.run()

    def judge(self, decl=None):
        return analyze_cr.analyze_segment(self.root, None, decl or declaration())

    def evidence_text(self):
        return "\n".join(p.read_text(errors="replace") for p in self.root.rglob("*") if p.is_file()
                         and p.name != "collector.py")


class EffectiveSettingsTests(Round1Base):
    def test_all_on_by_compiled_default_is_recorded_on_and_valid(self):
        """§5.2's fixture: no switch in the environment but safe_restart; the gauge says on."""
        c, rc = self.round1_run()
        self.assertEqual(rc, 0, self.result()["reason"])
        config = self.run_doc()["config"]
        self.assertEqual(config["effective_switches"], ALL_ON)
        self.assertEqual(config["switches"], ALL_ON)
        self.assertEqual(config["switch_sources"]["utp"], "default")
        self.assertEqual(config["switch_sources"]["safe_restart"], "env")
        self.assertEqual(config["switch_env"]["utp"], "unset")
        self.assertEqual(config["switch_env"]["safe_restart"], "true")
        report = self.judge()
        self.assertEqual(report["verdict"], "valid", [x for x in report["checks"] if not x["ok"]])
        self.assertTrue([x for x in report["checks"] if x["check"] == "declared_switches"][0]["ok"])

    def test_explicit_all_off_is_recorded_off_and_valid(self):
        self.arm = "C"
        sim = gr.Round1Sim(arm="C", switches=gr.mk.ALL_OFF)
        c, rc = self.round1_run(sim=sim, gauge=ALL_OFF, env=env_for(ALL_OFF))
        self.assertEqual(rc, 0, self.result()["reason"])
        config = self.run_doc()["config"]
        self.assertEqual(config["switches"], ALL_OFF)
        self.assertEqual(set(config["switch_sources"].values()), {"env"})
        self.assertEqual(config["switch_env"]["utp"], "false")
        report = self.judge()
        self.assertEqual(report["verdict"], "valid", [x for x in report["checks"] if not x["ok"]])

    def test_an_environment_that_disagrees_with_the_gauge_records_the_gauge(self):
        """The gauge is the effective value; the environment's value sits beside it."""
        env = env_for({"safe_restart": True, "utp": False})
        gauge = dict(ALL_ON, utp=True)
        self.round1_run(env=env, gauge=gauge)
        config = self.run_doc()["config"]
        self.assertTrue(config["switches"]["utp"])
        self.assertEqual((config["switch_env"]["utp"], config["switch_sources"]["utp"]), ("false", "env"))

    def test_without_the_gauge_an_unset_switch_is_unknown_not_off(self):
        self.round1_run(gauge=None)
        config = self.run_doc()["config"]
        self.assertNotIn("effective_switches", config)
        self.assertIsNone(config["switches"]["utp"])
        self.assertEqual(config["switch_sources"]["utp"], "unset")
        self.assertTrue(config["switches"]["safe_restart"])
        self.assertIn("switch gauge", (self.root / "events.log").read_text())
        report = self.judge()
        self.assertEqual(report["verdict"], "invalid")
        failed = {x["check"] for x in report["checks"] if not x["ok"]}
        self.assertTrue(failed & {"configuration_identity_recorded", "effective_switches_recorded"}, failed)

    def test_a_partial_or_malformed_gauge_is_unknown(self):
        self.assertIsNone(collect.switch_gauge("\n".join(gauge_lines(ALL_ON)[:-1])))
        bad = gauge_lines(ALL_ON) + ['lodestar_dht_switch{switch="utp"} 1']
        self.assertIsNone(collect.switch_gauge("\n".join(bad)))
        two = [x.replace(" 1", " 2") for x in gauge_lines(ALL_ON)]
        self.assertIsNone(collect.switch_gauge("\n".join(two)))
        self.assertEqual(collect.switch_gauge("\n".join(gauge_lines(ALL_ON))), ALL_ON)

    def test_boundaries_carry_the_gauge_and_snapshots_keep_the_bundle_series(self):
        self.round1_run()
        marks = [r for r in self.rows() if r.get("boundary")]
        self.assertTrue(marks)
        self.assertTrue(all(r["api"]["switches"] == ALL_ON for r in marks))
        prom = (self.root / "metrics" / "00003.prom").read_text()
        for line in ('dht_switch{switch="utp"} 1', "dht_hints_captured_total", "fetch_stream_batches_total",
                     'dht_target_prefix_queries_total{kind="sample"}',
                     'dht_sample_cooling_reason{reason="first_failure"}'):
            self.assertIn("lodestar_" + line, prom)

    def test_old_runs_keep_config_identitys_meaning(self):
        """§8 item 8: without --round, an unset switch is still recorded false from `default`."""
        identity = collect.config_identity({"LODESTAR_DHT_UTP": "true"})
        self.assertFalse(identity["switches"]["lookup_end"])
        self.assertEqual(identity["switch_sources"]["lookup_end"], "default")
        self.assertNotIn("switch_env", identity)


class PlacementAndIdentityTests(Round1Base):
    def test_run_json_carries_the_binding_fields(self):
        self.round1_run(repeat=1)
        run = self.run_doc()
        self.assertEqual(run["run_id"], "r1-a1-d1-B")
        self.assertEqual(run["round1"], {"round": 1, "attempt": "r1-a1", "day": 1, "arm": "B", "repeat": 1})
        self.assertEqual(run["host_identity"], collect.salted_hash(SALT, "host", MACHINE_ID))
        self.assertEqual(run["network_identity"], {"uplink_hash": collect.salted_hash(SALT, "ip", PUBLIC_IP),
                                                   "provider": "pia", "protocol": "wireguard"})
        self.assertRegex(run["host_identity"], analyze_cr.HASH.pattern)
        self.assertTrue(run["settings"]["round1"]["coordinated_shutdown"])

    def test_a_derived_run_id_is_unique_and_well_formed(self):
        args = args_for(self.root, "--run-kind", "comb", "--round", "1", "--attempt", "r1-a1", "--day", "2",
                        "--arm", "A")
        collect.resolve_defaults(args)
        one, two = collect.parse_round1(args)[1], collect.parse_round1(args)[1]
        self.assertNotEqual(one, two)
        self.assertRegex(one, r"^r1-r1-a1-d2-A-[0-9a-f]{8}$")

    def test_evidence_holds_no_address_salt_or_machine_id(self):
        self.round1_run()
        text = self.evidence_text()
        for secret in (PUBLIC_IP, EXIT_IP["B"], SALT.decode(), MACHINE_ID, PASSWORD, "203.0.113.9"):
            self.assertNotIn(secret, text)

    def test_egress_is_hashed_at_bring_up_and_every_boundary(self):
        self.round1_run()
        rows = self.rows()
        want = collect.salted_hash(SALT, "ip", EXIT_IP["B"])
        self.assertEqual(rows[0]["egress"], {"read": "ok", "hash": want})
        marks = [r for r in rows if r.get("boundary")]
        self.assertEqual(sum(len(r["boundary"]) for r in marks), 3)
        self.assertTrue(all(r["egress"] == {"read": "ok", "hash": want} for r in marks))
        self.assertTrue(all(pid == 4242 for pid in self.egress_lookups))  # the crawler's own process

    def test_a_failed_egress_read_is_retried_within_the_boundary_tolerance(self):
        calls = []

        def flaky():
            calls.append(1)
            if len(calls) == 2:  # the first boundary's read
                raise OSError("tunnel busy")
            return EXIT_IP["B"]
        self.round1_run(egress=flaky)
        rows = self.rows()
        first = next(i for i, r in enumerate(rows) if r.get("boundary"))
        self.assertEqual(rows[first]["egress"], {"read": "failed"})
        self.assertEqual(rows[first + 1]["egress"]["read"], "ok")
        self.assertNotIn("boundary", rows[first + 1])

    def test_a_failed_read_at_the_final_boundary_is_retried_there(self):
        """Runner's review of #1150: no later scrape retries the final boundary, so it retries
        in place, inside rule 1.4's 90 s, each reading with its own time."""
        calls = []

        def flaky():
            calls.append(1)
            if len(calls) == 4:  # bring-up, boundaries 0 and 1, then the final boundary (2 h)
                raise OSError("echo service hiccup")
            return EXIT_IP["B"]
        c, rc = self.round1_run(egress=flaky)
        self.assertEqual(rc, 0, self.result()["reason"])
        final = [r for r in self.rows() if 2 in (r.get("boundary") or [])][0]
        self.assertEqual(final["egress"], {"read": "failed"})
        retry = final["egress_retries"][-1]
        self.assertEqual(retry["read"], "ok")
        late = (collect.datetime.fromisoformat(retry["utc"].replace("Z", "+00:00"))
                - collect.datetime.fromisoformat(final["time"].replace("Z", "+00:00"))).total_seconds()
        self.assertLessEqual(late, collect.BOUNDARY_SECONDS)

    def test_a_tail_goes_on_after_the_window_and_leaves_it_as_it_was(self):
        """X-cr-balanced-rate: the memory line's extra hours."""
        plain, rc = self.round1_run()
        self.assertEqual(rc, 0, self.result()["reason"])
        self.assertNotIn("tail_hours", self.run_doc()["settings"])
        before = self.judge()
        self.root = self.tmp / "tailed"
        self.clock.t = 0.0
        calls = []

        def flaky():
            calls.append(1)
            if len(calls) == 5:  # bring-up, hours 0 to 2, then the tail's end, which is tried again in place
                raise OSError("echo service hiccup")
            return EXIT_IP["B"]
        tailed, rc = self.round1_run("--tail-hours", "1", egress=flaky)
        self.assertEqual((rc, self.result()["reason"]), (0, "baseline_window_complete"))
        self.assertEqual(self.run_doc()["settings"]["tail_hours"], 1)
        rows = self.rows()
        self.assertEqual([k for r in rows for k in r.get("boundary") or []], [0, 1, 2, 3])
        self.assertEqual(rows[-1]["egress_retries"][-1]["read"], "ok")
        after = self.judge()
        self.assertEqual((after["verdict"], after["window_hours"]), ("valid", 2), [x for x in after["checks"] if not x["ok"]])
        self.assertEqual(after["numerator"], before["numerator"])
        self.assertEqual(after["memory"], before["memory"])
        self.assertNotIn("memory_with_tail", before)
        self.assertAlmostEqual(after["memory_with_tail"]["to_hour"], 3 * 300 / 3600)

    def test_the_deadline_leaves_room_for_the_tail(self):
        """Hours of real length: without the tail in it, the collector gives up after about 8 here."""
        _, rc = self.round1_run("--tail-hours", "9", hours=1, hour_seconds=3600)
        self.assertEqual((rc, self.result()["reason"]), (0, "baseline_window_complete"))
        self.assertGreater(self.rows()[-1]["elapsed_seconds"], 10 * 3600)

    def test_a_tail_is_12_hours_and_for_a_round_alone(self):
        self.assertIn("12 outside a rehearsal", self.refuse_tail("6"))
        self.assertIn("12 outside a rehearsal", self.refuse_tail("-12"))
        self.assertIn("12 outside a rehearsal", self.refuse_tail("-1", rehearsal=True))
        self.assertIsNone(self.refuse_tail("12"))
        self.assertIn("with --round", self.refuse_tail("12", placed=False))

    def refuse_tail(self, hours, placed=True, rehearsal=False):
        write_cgroup(self.cgroup)
        self.n = getattr(self, "n", 0) + 1
        argv = [x for x in self.spec_args("comb", *(self.round1_args() if placed else []), "--tail-hours", hours) if x != "--rehearsal"]
        args = args_for(self.tmp / f"tail{self.n}", "--url", self.lodestar.url, *argv, intensity="balanced")
        args.warmup_minutes, args.baseline_hours, args.hour_seconds, args.rehearsal = 60, 24, 3600, rehearsal
        args.sample_seconds = collect.SAMPLE_SECONDS
        args.ip_echo_url = "https://example.invalid"
        c = collect.Collector(args, collect.DockerInstance(SpecDocker(), "lodestar", self.cgroup), volumes=fixed_volumes(),
                              ip_lookup=lambda url: PUBLIC_IP, host_id=lambda: MACHINE_ID, api_call=FakeAPI(intensity="balanced"))
        try:
            c.prepare_spec()
        except SystemExit as error:
            return str(error.code)

    def test_a_slow_final_retry_is_stamped_when_it_began(self):
        calls = []

        def slow():
            calls.append(1)
            if len(calls) == 4:
                raise OSError("echo service hiccup")
            if len(calls) == 5:
                self.clock.t += 45  # a read that takes 45 s
            return EXIT_IP["B"]
        self.round1_run(egress=slow)
        final = [r for r in self.rows() if 2 in (r.get("boundary") or [])][0]
        retry = final["egress_retries"][-1]
        began = (collect.datetime.fromisoformat(retry["utc"].replace("Z", "+00:00"))
                 - collect.datetime.fromisoformat(final["time"].replace("Z", "+00:00"))).total_seconds()
        self.assertEqual((retry["read"], began), ("ok", collect.FINAL_EGRESS_GAP))

    def own_address(self, *answers):
        """A lookup of the machine's own address: these answers in turn, then the last for good.
        The first is the launch's; an exception is raised."""
        left = list(answers)

        def lookup(url):
            answer = left.pop(0) if len(left) > 1 else left[0]
            if isinstance(answer, Exception):
                raise answer
            return answer
        return lookup

    def checks(self, name, report):
        return [c["ok"] for c in report["checks"] if c["check"] == name]

    def test_the_machines_own_address_is_hashed_beside_every_exit(self):
        self.round1_run()
        want = {"read": "ok", "hash": collect.salted_hash(SALT, "ip", PUBLIC_IP)}
        read = [r for r in self.rows() if "egress" in r]
        self.assertEqual([r["uplink"] for r in read], [want] * len(read))
        self.assertNotIn("public_ip_tries", json.dumps(read))
        self.assertEqual(self.checks("exit_never_the_uplink", self.judge()), [True])

    def test_a_change_of_the_machines_own_address_is_recorded_and_the_window_stands(self):
        self.round1_run(own=self.own_address(PUBLIC_IP, PUBLIC_IP, PUBLIC_IP, "198.51.100.77"))
        self.assertIn("changed", [r.get("public_ip") for r in self.rows()])
        self.assertNotIn("198.51.100.77", self.evidence_text())
        report = self.judge()
        self.assertEqual((report["verdict"], report["uplink_changes"]), ("valid", 1), report["verdict_reasons"])

    def test_an_exit_by_the_machines_new_address_is_a_leak(self):
        self.round1_run(own=self.own_address(PUBLIC_IP, PUBLIC_IP, PUBLIC_IP, EXIT_IP["B"]))
        report = self.judge()
        self.assertEqual((report["verdict"], self.checks("exit_never_the_uplink", report)), ("invalid", [False]))

    def test_the_same_change_without_the_record_still_voids_an_older_run(self):
        """The old fixture: the same run as a collector before X-cr-qual-collect wrote it."""
        self.round1_run(own=self.own_address(PUBLIC_IP, PUBLIC_IP, PUBLIC_IP, "198.51.100.77"))
        path = self.root / "samples.jsonl"
        rows = [json.loads(x) for x in path.read_text().splitlines()]
        for row in rows:
            row.pop("uplink", None)
        path.write_text("".join(json.dumps(x) + "\n" for x in rows))
        report = self.judge()
        self.assertEqual((report["verdict"], report["verdict_reasons"]),
                         ("invalid", ["public_ip_checked_each_boundary", "public_ip_unchanged"]))
        self.assertNotIn("uplink_changes", report)

    def test_a_failed_read_of_the_machines_address_is_tried_again_at_every_check(self):
        hiccup = OSError("echo service hiccup")
        # the launch, bring-up, the two first checks, then two failures at the final one
        self.round1_run(own=self.own_address(PUBLIC_IP, PUBLIC_IP, PUBLIC_IP, PUBLIC_IP, hiccup, hiccup, PUBLIC_IP))
        final = [r for r in self.rows() if 2 in (r.get("boundary") or [])][0]
        self.assertEqual((final["public_ip"], final["public_ip_tries"], final["uplink"]["read"]), ("unchanged", 3, "ok"))
        self.assertEqual(self.judge()["verdict"], "valid")

    def test_a_check_that_missed_the_machines_address_reads_both_again(self):
        """At an hour the next scrape does it; at the last one the collector does, in place."""
        down = OSError("echo service down")
        good = [PUBLIC_IP] * 2
        for at, before in ((0, good), (2, good + [PUBLIC_IP] * 2)):
            with self.subTest(at=at):
                self.setUp()
                self.round1_run(own=self.own_address(*before, *[down] * 3, PUBLIC_IP))
                rows = self.rows()
                i = next(i for i, r in enumerate(rows) if at in (r.get("boundary") or []))
                self.assertEqual((rows[i]["uplink"], rows[i]["egress"]["read"]), ({"read": "failed"}, "ok"))
                again = rows[i]["egress_retries"][-1] if at == 2 else rows[i + 1]["egress"]
                own = again["uplink"] if at == 2 else rows[i + 1]["uplink"]
                self.assertEqual((again["read"], own["read"]), ("ok", "ok"))
                report = self.judge()
                self.assertEqual((report["verdict"], report["verdict_reasons"]), ("valid", []))

    def test_a_final_retry_reads_the_machines_address_again(self):
        exits = [EXIT_IP["B"]] * 3 + [OSError("tunnel busy"), "198.51.100.77"]
        own = self.own_address(*[PUBLIC_IP] * 5, "198.51.100.77")
        self.round1_run(own=own, egress=self.answers(exits))
        final = [r for r in self.rows() if 2 in (r.get("boundary") or [])][0]
        retry = final["egress_retries"][-1]
        self.assertEqual(retry["hash"], retry["uplink"]["hash"])
        self.assertEqual(self.checks("exit_never_the_uplink", self.judge()), [False])

    def answers(self, values):
        left = list(values)

        def lookup():
            answer = left.pop(0) if len(left) > 1 else left[0]
            if isinstance(answer, Exception):
                raise answer
            return answer
        return lookup

    def test_a_new_address_with_a_new_exit_voids_the_window(self):
        self.round1_run(own=self.own_address(*[PUBLIC_IP] * 3, "198.51.100.77"),
                        egress=self.answers([EXIT_IP["B"]] * 2 + [EXIT_IP["A"]]))
        self.assertIn("public_ip_unchanged", self.judge()["verdict_reasons"])

    def test_every_change_of_the_machines_address_is_counted(self):
        self.round1_run(own=self.own_address(PUBLIC_IP, PUBLIC_IP, "198.51.100.77", PUBLIC_IP))
        self.assertEqual(self.judge()["uplink_changes"], 2)

    def test_a_change_isnt_waived_without_a_declaration(self):
        self.round1_run(own=self.own_address(PUBLIC_IP, PUBLIC_IP, PUBLIC_IP, "198.51.100.77"))
        self.assertEqual(self.checks("public_ip_unchanged", self.judge()), [True])
        self.assertEqual(self.checks("public_ip_unchanged", analyze_cr.analyze_segment(self.root, None, None)), [False])

    def test_an_address_read_in_a_row_without_an_exit_still_finds_a_leak(self):
        """At bring-up the exit reads and the machine's address fails three times; the next scrape
        reads that address alone, and it's the exit's. Later reads give the launch's address again."""
        down = OSError("echo service down")
        self.round1_run(own=self.own_address(PUBLIC_IP, *[down] * 3, EXIT_IP["B"], PUBLIC_IP))
        rows = self.rows()
        self.assertEqual((rows[0]["egress"]["read"], rows[0]["uplink"]["read"]), ("ok", "failed"))
        self.assertEqual((rows[1].get("egress"), rows[1]["uplink"]["hash"]), (None, rows[0]["egress"]["hash"]))
        report = self.judge()
        self.assertEqual((report["verdict"], self.checks("exit_never_the_uplink", report)), ("invalid", [False]))

    def test_an_address_recorded_in_part_still_finds_a_leak(self):
        """The machine's address moved before bring-up, the exit is the new one, and one look lacks the record."""
        self.round1_run(own=self.own_address(PUBLIC_IP, EXIT_IP["B"]))
        self.assertEqual(self.checks("exit_never_the_uplink", self.judge()), [False])
        path = self.root / "samples.jsonl"
        rows = [json.loads(x) for x in path.read_text().splitlines()]
        next(r for r in rows if r.get("boundary")).pop("uplink")
        path.write_text("".join(json.dumps(x) + "\n" for x in rows))
        self.assertEqual(self.checks("exit_never_the_uplink", self.judge()), [False])

    def test_an_hours_check_reads_the_machines_address_then_the_exit_then_the_settings(self):
        order, api = [], FakeAPI()

        def called(what, answer):
            order.append((self.clock.t, what))
            return answer

        def settings(method, url, body, cookie):
            if "/insights/events" in url:
                order.append((self.clock.t, "api"))
            return api(method, url, body, cookie)
        self.round1_run(own=lambda url: called("own", PUBLIC_IP), egress=lambda: called("exit", EXIT_IP["B"]), api=settings)
        hours = {t for t, what in order if what == "api"}
        self.assertEqual(len(hours), 3)
        for hour in hours:
            self.assertEqual(list(dict.fromkeys(what for t, what in order if t == hour)), ["own", "exit", "api"])

    def test_the_last_hour_is_always_tried_again_however_late_its_reading_was(self):
        """The last scrape comes 59 s after the hour and its exit read hangs for 30 s: 90 s are gone."""
        c, _ = self.round1_run()
        self.clock.t += 89
        started = self.clock.t - 1000
        out = c.final_egress_retries(1000 - 89, started)
        self.assertEqual([x["read"] for x in out], ["ok"])
        c.egress.lookup = lambda pid, down=self.answers([OSError("down")]): down()
        self.assertEqual(len(c.final_egress_retries(1000 - 89, self.clock.t - 1000)), 1)  # one, not three

    def test_a_partly_recorded_run_is_judged_by_the_older_rule(self):
        self.round1_run(own=self.own_address(PUBLIC_IP, PUBLIC_IP, PUBLIC_IP, "198.51.100.77"))
        path = self.root / "samples.jsonl"
        rows = [json.loads(x) for x in path.read_text().splitlines()]
        next(r for r in rows if "uplink" in r).pop("uplink")
        path.write_text("".join(json.dumps(x) + "\n" for x in rows))
        self.assertIn("public_ip_unchanged", self.judge()["verdict_reasons"])

    def test_the_tries_are_5_s_apart_and_none_starts_after_30_s(self):
        self.assertEqual((collect.CHECK_TRIES, collect.CHECK_GAP, collect.CHECK_BUDGET), (3, 5, 30))
        c, _ = self.round1_run()
        for spent, want in ((0, [0, 5, 10]), (21, [21, 26]), (26, [26])):  # by the machine's address, before this
            start = self.clock.clock()
            self.clock.t += spent
            self.assertEqual([self.clock.clock() - start for _ in c.tries(start)], want)

    def test_settings_share_the_30_s_with_what_came_before(self):
        api = FakeAPI()

        def down(method, url, body, cookie):
            return (500, {}, b"") if "/insights/events" in url else api(method, url, body, cookie)
        asked = []

        def slow(url):  # the launch and bring-up at once, then 21 s at each check
            asked.append(1)
            self.clock.t += 21 if len(asked) > 2 else 0
            return PUBLIC_IP
        self.round1_run(api=down, own=slow)
        self.assertEqual([r["api"]["tries"] for r in self.rows() if r.get("boundary")], [2, 2, 2])

    def test_a_machine_address_that_stays_unreadable_fails_the_check_as_before(self):
        self.round1_run(own=self.own_address(PUBLIC_IP, PUBLIC_IP, PUBLIC_IP, PUBLIC_IP, OSError("down")))
        final = [r for r in self.rows() if 2 in (r.get("boundary") or [])][0]
        self.assertEqual((final["public_ip"], final["public_ip_tries"], final["uplink"]), ("failed", 3, {"read": "failed"}))
        self.assertEqual(self.judge()["verdict_reasons"], ["public_ip_checked_each_boundary"])

    def test_a_failed_settings_read_is_tried_again_and_the_tries_are_recorded(self):
        api = FakeAPI()
        real, calls = api.__call__, []

        def flaky(method, url, body, cookie):
            if "/insights/events" in url:
                calls.append(1)
                if len(calls) <= 2:
                    return 500, {}, b""
            return real(method, url, body, cookie)
        self.round1_run(api=flaky)
        marks = [r for r in self.rows() if r.get("boundary")]
        self.assertEqual([r["api"].get("tries") for r in marks], [3, None, None])
        self.assertEqual(self.judge()["verdict"], "valid")

    def test_no_new_try_starts_once_the_budget_is_spent(self):
        def slow(url):
            self.clock.t += 20 if self.asked else 0
            self.asked += 1
            if self.asked > 4:
                raise OSError("slow and down")
            return PUBLIC_IP
        self.asked = 0
        self.round1_run(own=slow)
        final = [r for r in self.rows() if 2 in (r.get("boundary") or [])][0]
        self.assertEqual((final["public_ip"], final.get("public_ip_tries")), ("failed", 2))

    def test_boundaries_carry_the_gauge_even_when_the_api_fails(self):
        api = FakeAPI()
        real = api.__call__

        def failing(method, url, body, cookie):
            if "/insights/events" in url:
                return 500, {}, b""
            return real(method, url, body, cookie)
        self.round1_run(api=failing)
        marks = [r for r in self.rows() if r.get("boundary")]
        self.assertTrue(all(r["api"].get("error") == "unavailable" and r["api"]["switches"] == ALL_ON for r in marks))

    def test_the_uplink_and_the_egress_hash_alike_when_the_tunnel_is_bypassed(self):
        """Both are kind `ip`: a crawler leaving by the uplink shows the uplink's hash."""
        self.round1_run(egress=lambda: PUBLIC_IP)
        run = self.run_doc()
        self.assertEqual(self.rows()[0]["egress"]["hash"], run["network_identity"]["uplink_hash"])


class StartAndBoundsTests(Round1Base):
    def test_cr0w_first_start_opens_within_minutes(self):
        """§5.2's fixture: a first start on a CR-0w build samples at once (reason first_start)."""
        sim = gr.Round1Sim(reason="first_start")
        self.round1_run(sim=sim)
        rows = self.rows()
        first = next(r for r in rows if r.get("boundary"))
        self.assertLessEqual(first["elapsed_seconds"], 2 * 60 + 70)  # T_open at the first scrape, then the warm-up

    def test_cr0w_with_safe_restart_off_opens_within_minutes_too(self):
        """The 6 h rule for a zero beside `off` was for pre-CR-0w builds; the gauge shows off."""
        sim = gr.Round1Sim(reason="off")
        gauge = dict(ALL_ON, safe_restart=False)
        self.round1_run(sim=sim, gauge=gauge, env=env_for({"safe_restart": False}))
        first = next(r for r in self.rows() if r.get("boundary"))
        self.assertLess(first["elapsed_seconds"], 10 * 60)

    def test_open_eligible_keeps_its_old_reading_without_the_gauge(self):
        zero_off = {"dht_sample_suppression_seconds": 0, "suppression_reason": "off"}
        self.assertFalse(collect.open_eligible(zero_off, 120))
        self.assertFalse(collect.open_eligible(zero_off, 120, True))
        self.assertTrue(collect.open_eligible(zero_off, 120, False))
        self.assertFalse(collect.open_eligible(zero_off, 30, False))
        self.assertTrue(collect.open_eligible(dict(zero_off, suppression_reason="first_start"), 5, True))

    def test_an_aggressive_arm_runs_above_balanceds_outstanding_bound(self):
        self.arm, self.preset = "A", "aggressive"
        sim = gr.Round1Sim(arm="A", preset="aggressive")
        sim.outstanding = lambda e: 3000
        c, rc = self.round1_run(sim=sim)
        self.assertEqual(rc, 0, self.result()["reason"])
        self.assertEqual(self.run_doc()["settings"]["round1"]["bounds"],
                         {"peer_requests": 256, "outstanding": 4096, "frontier": 40_000})

    def test_a_balanced_arm_still_stops_over_its_own_bound(self):
        sim = gr.Round1Sim()
        sim.outstanding = lambda e: 1500
        c, rc = self.round1_run(sim=sim)
        self.assertEqual(self.result()["reason"], "three_consecutive_capacity_violations")

    def test_preset_slots_raise_the_peer_request_bound(self):
        """With dht.preset_slots on, Balanced's 128 slots: 60 running is in bounds."""
        sim = gr.Round1Sim()
        base = sim.snapshot
        sim.snapshot = lambda e, row: [x if not x.startswith("lodestar_dht_peer_active ") else "lodestar_dht_peer_active 60"
                                       for x in base(e, row)]
        c, rc = self.round1_run(sim=sim)
        self.assertEqual(rc, 0, self.result()["reason"])
        off = dict(ALL_ON, preset_slots=False)
        self.root = self.tmp / "run2"
        self.clock.t = 0.0
        c, rc = self.round1_run(sim=sim, gauge=off)
        self.assertEqual(self.result()["reason"], "three_consecutive_capacity_violations")

    def test_without_the_gauge_the_bounds_are_the_declared_presets(self):
        c = collect.Collector.__new__(collect.Collector)
        c.args = args_for(self.root, intensity="aggressive")
        self.assertEqual(c.round1_bounds(None), {"peer_requests": 256, "outstanding": 4096, "frontier": 40_000})

    def frontier_run(self, frontier, gauge=ALL_ON):
        """A run whose dht_sample_frontier reads `frontier` throughout."""
        sim = gr.Round1Sim()
        base = sim.snapshot
        sim.snapshot = lambda e, row: base(e, row) + [f"lodestar_dht_sample_frontier {frontier}"]
        return self.round1_run(sim=sim, gauge=gauge)

    def test_the_sample_queue_bound_follows_the_escalation_switch(self):
        """X-cr-round1-day1-fixes: with dht.sample_backoff_escalate on, the gauge counts the
        frontier and the held queue, each up to 20,000, so day 1's arm B (20,008) was in bounds."""
        self.assertTrue(ALL_ON["sample_backoff_escalate"])
        c, rc = self.frontier_run(20_008)
        self.assertEqual(rc, 0, self.result()["reason"])
        self.assertEqual(self.run_doc()["settings"]["round1"]["bounds"]["frontier"], 40_000)
        for name, frontier, gauge in (("over", 40_001, ALL_ON),
                                      ("off", 20_001, dict(ALL_ON, sample_backoff_escalate=False))):
            self.root = self.tmp / f"run-{name}"
            self.clock.t = 0.0
            c, rc = self.frontier_run(frontier, gauge)
            self.assertEqual(self.result()["reason"], "three_consecutive_capacity_violations", name)

    def test_without_the_gauge_the_sample_queue_bound_is_the_higher(self):
        c, rc = self.frontier_run(40_000, gauge=None)
        self.assertEqual(rc, 0, self.result()["reason"])
        self.assertEqual(collect.frontier_bound(None), 40_000)
        self.assertEqual(collect.frontier_bound(dict(ALL_ON, sample_backoff_escalate=False)), 20_000)
        self.assertEqual(collect.frontier_bound(dict(ALL_ON, sample_backoff_escalate=True)), 40_000)

    def test_the_sample_queue_cap_is_the_samplers(self):
        source = (ROOT / "crates/dht/src/node/sampler.rs").read_text()
        self.assertIn(f"const MAX_FRONTIER: usize = {collect.MAX_FRONTIER:_};", source)
        self.assertIn("self.frontier.len() + self.held.len()", source)  # frontier_len, the gauge

    def test_the_presets_caps_are_the_analyzers(self):
        self.assertEqual(collect.PRESET_OUTSTANDING, dict(analyze_cr.PRESET_OUTSTANDING))
        self.assertEqual(collect.PRESET_SLOTS, analyze_cr.PRESET_SLOTS)


class LaunchTests(Round1Base):
    def refused(self, *extra, **kw):
        with self.assertRaises(SystemExit) as caught:
            self.round1_run(*extra, **kw)
        return str(caught.exception)

    def test_round1_refuses_what_it_cant_record(self):
        self.assertIn("without --stop", self.refused("--stop"))
        self.assertIn("machine ID", self.refused(host_id=lambda: None))

    def test_the_salt_must_be_private(self):
        path = self.salt_file()
        real = self.salt_file
        self.salt_file = lambda: (path.chmod(0o644), path)[1]
        self.assertIn("owner only", self.refused())
        self.salt_file = lambda: (path.write_bytes(b"short"), path.chmod(0o600), path)[2]
        self.assertIn("at least", self.refused())
        self.salt_file = real

    def test_round1_options_are_refused_on_other_run_kinds(self):
        write_cgroup(self.cgroup)
        instance = collect.DockerInstance(SpecDocker(), "lodestar", self.cgroup, clock=self.clock.clock,
                                          sleep=self.clock.sleep)
        args = args_for(self.root, "--url", self.lodestar.url, "--round", "1", "--attempt", "r1-a1", "--day", "1",
                        "--arm", "B")
        c = collect.Collector(args, instance, clock=self.clock.clock, sleep=self.clock.sleep, now=self.clock.now,
                              volumes=fixed_volumes())
        with self.assertRaises(SystemExit) as caught:
            c.prepare()
        self.assertIn("--run-kind comb", str(caught.exception))

    def test_round1_options_need_round(self):
        args = args_for(self.root, "--run-kind", "comb", "--arm", "B")
        collect.resolve_defaults(args)
        with self.assertRaises(SystemExit):
            collect.parse_round1(args)
        for bad in (["--day", "1", "--arm", "b"], ["--day", "1", "--arm", "B", "--attempt", "a b"]):
            args = args_for(self.root, "--run-kind", "comb", "--round", "1", "--attempt", "r1-a1", *bad)
            collect.resolve_defaults(args)
            if "--attempt" in bad[2:]:
                args.attempt = "a b"
            with self.assertRaises(SystemExit):
                collect.parse_round1(args)

    def test_an_unreadable_uplink_refuses_the_launch(self):
        write_cgroup(self.cgroup)
        write_net(self.tmp / "proc")
        self.lodestar.metrics = round1_metrics(self.clock, gr.Round1Sim())
        instance = collect.DockerInstance(SpecDocker(env=env_for({"safe_restart": True})), "lodestar", self.cgroup,
                                          clock=self.clock.clock, sleep=self.clock.sleep, proc_root=self.tmp / "proc")
        args = args_for(self.root, "--url", self.lodestar.url, *self.spec_args("comb", *self.round1_args()))

        def down(url):
            raise OSError("no route")
        c = collect.Collector(args, instance, clock=self.clock.clock, sleep=self.clock.sleep, now=self.clock.now,
                              volumes=fixed_volumes(), ip_lookup=down, api_call=FakeAPI(),
                              run_command=lambda argv: None, egress_lookup=lambda pid: EXIT_IP["B"],
                              host_id=lambda: MACHINE_ID)
        with self.assertRaises(SystemExit) as caught:
            c.run()
        self.assertIn("uplink", str(caught.exception))


class NamespaceTests(unittest.TestCase):
    """in_netns joins the namespace in its own thread only; the caller's thread never moves."""

    def test_setns_runs_in_a_throwaway_thread_and_errors_come_back(self):
        import threading
        seen = []

        class Libc:
            def setns(self, fd, kind):
                seen.append((threading.current_thread().name, kind))
                return 0
        with mock.patch.object(collect.ctypes, "CDLL", lambda *a, **k: Libc()), \
                mock.patch.object(collect.os, "open", lambda *a: 99), mock.patch.object(collect.os, "close", lambda fd: None):
            self.assertEqual(collect.in_netns("/proc/1/ns/net", lambda: "ok"), "ok")
            with self.assertRaises(ValueError):
                collect.in_netns("/proc/1/ns/net", lambda: (_ for _ in ()).throw(ValueError("x")))
        self.assertEqual(seen[0], ("netns-lookup", collect.CLONE_NEWNET))

    def test_a_refused_setns_is_an_error_never_a_reading(self):
        class Libc:
            def setns(self, fd, kind):
                return -1
        with mock.patch.object(collect.ctypes, "CDLL", lambda *a, **k: Libc()), \
                mock.patch.object(collect.os, "open", lambda *a: 99), mock.patch.object(collect.os, "close", lambda fd: None):
            with self.assertRaises(OSError):
                collect.in_netns("/proc/1/ns/net", lambda: "never")
        egress = collect.Egress(SALT, lambda pid: collect.in_netns("/nonexistent/ns/net", lambda: "x"))
        self.assertEqual(egress.check(1), {"read": "failed"})

    @unittest.skipUnless(os.geteuid() == 0 and Path("/proc/self/ns/net").exists(), "needs root")
    def test_joining_our_own_namespace_works_as_root(self):
        self.assertEqual(collect.in_netns("/proc/self/ns/net", lambda: 7), 7)


if __name__ == "__main__":
    unittest.main()
