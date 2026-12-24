"""Tests for recovery.py and run.sh. Run with `python3 -I test_recovery.py` in
this folder (README "Files")."""
import json
import os
import sqlite3
import sys
import tempfile
import types
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)  # -I leaves the script's own folder off the path
import recovery as r  # noqa: E402

SCRAPE = """\
# HELP lodestar_verify_feed_upgraded_total Queued imports upgraded.
# TYPE lodestar_verify_feed_upgraded_total counter
lodestar_verify_feed_upgraded_total {up}
lodestar_verify_feed_lost_total{{reason="no_metadata"}} {nm}
lodestar_verify_feed_lost_total{{reason="queue_full"}} {qf}
lodestar_verify_feed_queued_total{{via="sighting"}} {sg}
lodestar_verify_feed_queued_total{{via="sweep"}} {sw}
lodestar_verify_feed_in_flight {inf}
lodestar_verify_feed_cursor {cur}
lodestar_verify_feed_max_id 50000000
lodestar_fetch_wanted_lookups {wl}
lodestar_fetch_wanted_lost_total {wlost}
lodestar_metadata_new_verified_total{{origin="network"}} {nv}
lodestar_metadata_new_verified_total{{origin="recovery"}} 0
lodestar_fetch_attempts_total{{transport="tcp"}} {at}
lodestar_fetch_attempts_total{{transport="utp"}} 0
lodestar_fetch_success_total{{transport="tcp"}} {ok}
lodestar_fetch_success_total{{transport="utp"}} 0
lodestar_fetch_pending 12
lodestar_dht_peer_info{{addr="203.0.113.7:6881",hash="0123456789abcdef0123456789abcdef01234567"}} 1
lodestar_torrents 46900000
"""


def text(**kw):
    base = dict(up=0, nm=0, qf=0, sg=0, sw=0, inf=10, cur=0, wl=4, wlost=0, nv=0, at=0, ok=0)
    base.update(kw)
    return SCRAPE.format(**base)


def sample(t, **kw):
    m, _ = r.parse(text(**kw))
    return {"t": t, "free_gib": 300.0, "m": m}


class Parse(unittest.TestCase):
    def test_keeps_only_the_listed_series_and_labels(self):
        m, dropped = r.parse(text(up=5, nm=7))
        self.assertEqual(m["verify_feed_upgraded_total"], 5)
        self.assertEqual(m['verify_feed_lost_total{reason="no_metadata"}'], 7)
        self.assertNotIn("torrents", m)
        self.assertFalse(any("dht_peer_info" in k for k in m))
        self.assertEqual(dropped, 0)

    def test_drops_an_unknown_label_value_or_an_extra_label(self):
        m, dropped = r.parse(
            'lodestar_verify_feed_lost_total{reason="203.0.113.7"} 3\n'
            'lodestar_verify_feed_upgraded_total{peer="x"} 1\n'
            "lodestar_verify_feed_queued_total 2\n"
            "lodestar_verify_feed_in_flight NaN\n"
            "lodestar_verify_feed_cursor 9\n")
        self.assertEqual(m, {"verify_feed_cursor": 9.0})
        self.assertEqual(dropped, 4)

    def test_needs_the_prefix_and_reads_a_timestamp(self):
        m, _ = r.parse("verify_feed_cursor 9\nlodestar_verify_feed_max_id 10 1700000000000\n")
        self.assertEqual(m, {"verify_feed_max_id": 10.0})


def fake_state(seq):
    it = iter(seq)

    def state():
        return next(it)
    return state


def st(gid="g1", lid="l1", started="s", running=True, health="healthy", restarts="0", pid="41"):
    return {"gluetun": {"id": gid, "started": started, "running": running,
                        "restarts": restarts, "health": health, "pid": pid},
            "lodestar": {"id": lid, "started": started, "running": True,
                         "restarts": "0", "health": "", "pid": "42"}}


NETDEV = """Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:     100       1    0    0    0     0          0         0      100       1    0    0    0     0       0          0
  eth0:  999999    5000    0    0    0     0          0         0   888888    4000    0    0    0     0       0          0
   wg0: {rx}    3000    0    0    0     0          0         0 {tx}    2000    0    0    0     0       0          0
"""


def netdev_seq(pairs):
    it = iter(pairs)

    def read(_pid):
        p = next(it)
        return NETDEV.replace("   wg0:", "  none:") if p is None else NETDEV.format(rx=p[0], tx=p[1])
    return read


def growing():
    n = [0]

    def read(_pid):
        n[0] += 1
        return NETDEV.format(rx=1000 * n[0], tx=500 * n[0])
    return read


class Clock:
    def __init__(self, t):
        self.t = t

    def __call__(self):
        return self.t

    def sleep(self, s):
        self.t += max(s, 1)


class Watch(unittest.TestCase):
    def run_watch(self, states, until, start=0, get=None, evs=None, netdev=None):
        d = tempfile.mkdtemp()
        a = types.SimpleNamespace(until=until, start=start, out=d, stack=d)
        clock = Clock(0)
        rc = r.watch(a, clock=clock, sleep=clock.sleep, state=fake_state(states),
                     get=get or (lambda: text(up=1)), free=lambda: 250.0,
                     seen_events=evs or (lambda ids, since, until: []),
                     netdev=netdev or growing())
        with open(os.path.join(d, "watch.json")) as f:
            w = json.load(f)
        lines = []
        p = os.path.join(d, "samples.jsonl")
        if os.path.exists(p):
            with open(p) as f:
                lines = [json.loads(x) for x in f]
        return rc, w, lines

    def test_scrapes_every_ten_minutes_and_ends_clean(self):
        rc, w, lines = self.run_watch([st()] * 200, until=3600)
        self.assertEqual(rc, 0)
        self.assertIsNone(w["stopped"])
        self.assertEqual(w["checks"], 60)
        self.assertEqual([x["t"] for x in lines], [0, 600, 1200, 1800, 2400, 3000])
        self.assertEqual(lines[0]["free_gib"], 250.0)

    def test_no_scrape_before_the_warm_up_ends(self):
        _, _, lines = self.run_watch([st()] * 200, until=3600, start=1800)
        self.assertEqual(lines[0]["t"], 1800)

    def test_every_change_is_a_stop(self):
        cases = {
            "STOP: gluetun replaced": st(gid="g2"),
            "STOP: lodestar replaced": st(lid="l2"),
            "STOP: gluetun restarted": st(started="s2"),
            "STOP: gluetun unhealthy": st(health="unhealthy"),
            "STOP: gluetun not running": st(running=False),
            "STOP: gluetun restarted ": st(pid="77"),
        }
        for want, bad in cases.items():
            with self.subTest(want):
                rc, w, _ = self.run_watch([st(), st(), bad] + [st()] * 50, until=3600)
                self.assertEqual(rc, 1)
                self.assertEqual(w["stopped"], want.strip())
                self.assertEqual(w["checks"], 1)

    def test_an_event_between_checks_is_a_stop(self):
        calls = []

        def evs(ids, since, until):
            calls.append((ids, since, until))
            return ["health_status", "health_status"] if len(calls) == 3 else []
        rc, w, _ = self.run_watch([st()] * 50, until=3600, evs=evs)
        self.assertEqual(rc, 1)
        self.assertEqual(w["stopped"], "STOP: a container event (health_status)")
        self.assertEqual(w["checks"], 2)
        self.assertEqual(calls[0][0], ["g1", "l1"])
        # Each window starts where the last ended: nothing between two checks is missed.
        self.assertEqual([c[1] for c in calls[1:]], [c[2] for c in calls[:-1]])

    def test_an_unknown_event_name_reads_as_other(self):
        with self.assertRaises(r.Stop) as e:
            r.check_events(["203.0.113.7"])
        self.assertEqual(str(e.exception), "STOP: a container event (other)")

    def test_wg0_missing_or_going_down_is_a_stop(self):
        for want, seq in {
            "STOP: no wg0 in gluetun's namespace": [(10, 10), None],
            "STOP: wg0's counters went down": [(10, 10), (20, 20), (5, 30)],
        }.items():
            with self.subTest(want):
                rc, w, _ = self.run_watch([st()] * 50, until=3600, netdev=netdev_seq(seq + [(99, 99)] * 60))
                self.assertEqual(rc, 1)
                self.assertEqual(w["stopped"], want)

    def test_no_wg0_at_the_start_is_a_stop(self):
        rc, w, _ = self.run_watch([st()] * 5, until=3600, netdev=netdev_seq([None]))
        self.assertEqual(w["stopped"], "STOP: no wg0 in gluetun's namespace")
        self.assertEqual(w["checks"], 0)

    def test_wg_counters_parse_proc_net_dev(self):
        self.assertEqual(r.wg_counters(NETDEV.format(rx=123, tx=456)), (123, 456))
        self.assertIsNone(r.wg_counters("   wg0: x y\n"))
        self.assertIsNone(r.wg_counters("  eth0: 1 2 3 4 5 6 7 8 9\n"))

    def test_a_late_tick_counts_the_scrapes_it_skips(self):
        d = tempfile.mkdtemp()
        a = types.SimpleNamespace(until=3600, start=0, out=d, stack=d)
        clock = Clock(0)

        def slow_get():
            if clock.t == 0:
                clock.t = 1900  # the first scrape took 31 minutes
            return text(up=1)
        rc = r.watch(a, clock=clock, sleep=clock.sleep, state=fake_state([st()] * 60), get=slow_get,
                     free=lambda: 1.0, seen_events=lambda *x: [], netdev=growing())
        with open(os.path.join(d, "watch.json")) as f:
            w = json.load(f)
        self.assertEqual(rc, 0)
        # Slots at 600, 1200 and 1800: the scrape at 1900 takes one, two are skipped.
        self.assertEqual(w["skipped_scrapes"], 2)

    def test_a_failed_scrape_is_a_stop(self):
        def boom():
            raise OSError("connection refused")
        rc, w, _ = self.run_watch([st()] * 10, until=3600, get=boom)
        self.assertEqual(rc, 1)
        self.assertEqual(w["stopped"], "STOP: the watch failed (OSError)")

    def test_a_scrape_with_none_of_the_series_is_a_stop(self):
        rc, w, _ = self.run_watch([st()] * 10, until=3600, get=lambda: "lodestar_torrents 1\n")
        self.assertEqual(rc, 1)
        self.assertEqual(w["stopped"], "STOP: a scrape with none of the series")


class Docker(unittest.TestCase):
    def test_events_asks_for_both_containers_and_the_listed_kinds(self):
        seen = {}

        def run(cmd, **kw):
            seen["cmd"] = cmd
            return types.SimpleNamespace(returncode=0, stdout="die\nhealth_status: unhealthy\n")
        kinds = r.events(["g1", "l1"], 100.7, 160.2, run=run)
        self.assertEqual(kinds, ["die", "health_status"])
        cmd = seen["cmd"]
        self.assertEqual(cmd[:6], ["docker", "events", "--since", "100", "--until", "160"])
        self.assertIn("container=g1", cmd)
        self.assertIn("container=l1", cmd)
        for e in r.EVENTS:
            self.assertIn("event=" + e, cmd)

    def test_unreadable_events_are_a_stop(self):
        with self.assertRaises(r.Stop):
            r.events(["g1"], 0, 1, run=lambda cmd, **kw: types.SimpleNamespace(returncode=1, stdout=""))

    def test_inspect_reads_the_pid(self):
        out = "abc|2026-12-19T00:00:00Z|true|0|healthy|4242\n"
        got = r.inspect("gluetun", run=lambda cmd, **kw: types.SimpleNamespace(returncode=0, stdout=out))
        self.assertEqual(got["pid"], "4242")
        self.assertEqual(got["health"], "healthy")


class Versions(unittest.TestCase):
    SCHEMA = "const MIGRATIONS: &[(i64, &str)] = &[\n    (1, V1),\n    (24, V24),\n    (25, V25),\n];\n"

    def store(self, version):
        d = tempfile.mkdtemp()
        db = os.path.join(d, "lodestar.db")
        c = sqlite3.connect(db)
        c.execute("CREATE TABLE schema_migrations (version INTEGER, applied_at INTEGER)")
        c.executemany("INSERT INTO schema_migrations VALUES (?, 0)", [(v,) for v in range(1, version + 1)])
        c.commit()
        c.close()
        rs = os.path.join(d, "schema.rs")
        with open(rs, "w") as f:
            f.write(self.SCHEMA)
        return db, rs

    def test_a_pending_migration(self):
        self.assertEqual(r.versions(*self.store(23)), {"store": 23, "build": 25, "pending": True})

    def test_none_pending(self):
        self.assertEqual(r.versions(*self.store(25)), {"store": 25, "build": 25, "pending": False})

    def test_leaves_no_file_beside_the_store(self):
        db, rs = self.store(25)
        listed = sorted(os.listdir(os.path.dirname(db)))
        r.versions(db, rs)
        self.assertEqual(sorted(os.listdir(os.path.dirname(db))), listed)

    def test_a_store_newer_than_the_build_is_a_stop(self):
        with self.assertRaises(r.Stop):
            r.versions(*self.store(26))

    def test_reads_this_repository_s_schema(self):
        path = os.path.join(HERE, "..", "..", "..", "..", "..", "crates", "store", "src", "schema.rs")
        with open(path) as f:
            self.assertGreaterEqual(r.build_version(f.read()), 25)


class Counts(unittest.TestCase):
    def test_counts_read_the_flags_and_quality(self):
        d = tempfile.mkdtemp()
        db = os.path.join(d, "lodestar.db")
        c = sqlite3.connect(db)
        c.executescript(
            "CREATE TABLE torrents (id INTEGER PRIMARY KEY, flags INTEGER, info_size INTEGER);"
            "CREATE TABLE import_quality (torrent_id INTEGER PRIMARY KEY, verification INTEGER);")
        rows = [
            (1, r.FILES_PARTIAL | r.IMPORTED, 0),          # partial, import not verified
            (2, r.IMPORTED, 0),                            # quality says verified
            (3, r.IMPORTED, 500),                          # legacy: a positive info_size reads verified
            (4, r.IMPORTED, 0),                            # no quality row, no info_size
            (5, r.FILES_PARTIAL | r.PRIVATE, 0),           # private: never queued
            (6, 0, 900),                                   # a crawled torrent
        ]
        c.executemany("INSERT INTO torrents VALUES (?, ?, ?)", rows)
        c.executemany("INSERT INTO import_quality VALUES (?, ?)", [(1, 1), (2, r.VERIFIED)])
        c.commit()
        c.close()
        self.assertEqual(r.counts(db), {"torrents": 6, "files_partial": 2,
                                        "imported_unverified": 2, "wanted_upper": 2})

    def test_no_store_is_a_stop(self):
        with self.assertRaises(r.Stop):
            r.counts(os.path.join(tempfile.mkdtemp(), "none.db"))


START = {"torrents": 46900000, "files_partial": 30000000, "imported_unverified": 31000000,
         "wanted_upper": 31500000}
END = {"torrents": 47100000, "files_partial": 29900000, "imported_unverified": 30880000,
       "wanted_upper": 31380000}


def day_samples():
    # 24 h of scrapes: 5,000 upgrades and 15,000 no-metadata losses an hour.
    out = []
    for h in range(25):
        out.append(sample(h * 3600, up=5000 * h, nm=15000 * h, qf=100 * h, sg=8000 * h,
                          sw=12000 * h, cur=(h * 2000000) % 50000000, inf=100 + h,
                          wl=4 + h % 3, wlost=14000 * h, nv=9000 * h, at=100000 * h,
                          ok=25000 * h))
    return out


class Report(unittest.TestCase):
    def test_the_derived_numbers(self):
        out = r.report(day_samples(), {"stopped": None}, START, END)
        m = out["measured"]
        self.assertEqual(m["hours"], 24.0)
        self.assertEqual(m["upgraded"], 120000)
        self.assertEqual(m["upgraded_per_hour"], 5000.0)
        self.assertEqual(m["upgraded_per_day"], 120000.0)
        self.assertEqual(m["lost_per_hour"], {"no_metadata": 15000.0, "queue_full": 100.0})
        self.assertEqual(m["queued"], {"sighting": 192000, "sweep": 288000})
        self.assertEqual(m["no_metadata_share"], 0.75)
        # 31,380,000 left at 480,000 ended a day: 65.4 days; a quarter upgrade.
        self.assertEqual(m["remaining"], 31380000)
        self.assertEqual(m["days_to_clear"], 65.4)
        self.assertEqual(m["remaining_upgrades_expected"], 7845000)
        self.assertEqual(m["crawl"]["new_verified_per_hour"], 9000.0)
        self.assertEqual(m["crawl"]["fetch_success_share"], 0.25)
        self.assertEqual(m["in_flight"], {"mean": 112.0, "max": 124})
        self.assertEqual(out["counts_change"]["files_partial"], -100000)

    def test_the_walk_counts_a_new_pass(self):
        w = r.walk([{"t": 0, "m": {"verify_feed_cursor": 40, "verify_feed_max_id": 100}},
                    {"t": 3600, "m": {"verify_feed_cursor": 90, "verify_feed_max_id": 100}},
                    {"t": 7200, "m": {"verify_feed_cursor": 30, "verify_feed_max_id": 120}}])
        # 50 ids, then the old pass's last 10 (90 to 100) and the new pass's first 30: 90 in 2 h.
        self.assertEqual(w, {"ids_per_hour": 45.0, "new_passes": 1, "pass_done": 0.25})

    def test_a_counter_that_goes_down_is_a_stop(self):
        s = [sample(0, up=10), sample(600, up=3)]
        with self.assertRaises(r.Stop):
            r.report(s, {}, START, END)

    def test_too_few_scrapes_measure_nothing(self):
        out = r.report([sample(0)], {"stopped": "STOP: gluetun restarted"}, START, None)
        self.assertIsNone(out["measured"])
        self.assertEqual(out["stopped"], "STOP: gluetun restarted")

    def test_no_rate_gives_no_days(self):
        out = r.report([sample(0), sample(3600)], {}, START, END)
        self.assertIsNone(out["measured"]["days_to_clear"])


class Clean(unittest.TestCase):
    def test_a_full_report_is_clean(self):
        out = r.report(day_samples(), {"stopped": None, "dropped_lines": 2}, START, END)
        self.assertEqual(r.clean(json.dumps(out, sort_keys=True, indent=1)), [])

    def test_each_banned_kind_is_found(self):
        for bad in ["0123456789abcdef0123456789abcdef", "203.0.113.7", "tracker.example:6881",
                    '"/opt/lodestar-recovery"', "123456789012"]:
            with self.subTest(bad):
                self.assertNotEqual(r.clean(json.dumps({"x": bad})), [])

    def test_build_withholds_an_unclean_report(self):
        d = tempfile.mkdtemp()
        with open(os.path.join(d, "watch.json"), "w") as f:
            json.dump({"stopped": "STOP: 203.0.113.7 replied"}, f)
        out, rc = r.build(d)
        self.assertEqual(rc, 1)
        self.assertEqual(json.loads(out), {"withheld": 1})

    def test_build_skips_a_cut_last_line_only(self):
        d = tempfile.mkdtemp()
        lines = [json.dumps(x) for x in day_samples()]
        with open(os.path.join(d, "samples.jsonl"), "w") as f:
            f.write("\n".join(lines) + "\n" + lines[0][:20])
        out, rc = r.build(d)
        self.assertEqual(json.loads(out)["scrapes"], 25)
        with open(os.path.join(d, "samples.jsonl"), "w") as f:
            f.write(lines[0][:20] + "\n" + "\n".join(lines) + "\n")
        out, rc = r.build(d)
        self.assertEqual(json.loads(out)["stopped"], "STOP: samples.jsonl can't be read")

    def test_build_reads_the_folder(self):
        d = tempfile.mkdtemp()
        with open(os.path.join(d, "samples.jsonl"), "w") as f:
            for s in day_samples():
                f.write(json.dumps(s) + "\n")
        for name, v in (("watch.json", {"stopped": None}), ("counts-start.json", START),
                        ("counts-end.json", END)):
            with open(os.path.join(d, name), "w") as f:
                json.dump(v, f)
        out, rc = r.build(d)
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out)["measured"]["upgraded"], 120000)


class Signals(unittest.TestCase):
    def test_a_signal_ends_the_watch_as_a_stop(self):
        import signal

        def state():
            r.on_signal(signal.SIGTERM, None)
        d = tempfile.mkdtemp()
        a = types.SimpleNamespace(until=3600, start=0, out=d, stack=d)
        clock = Clock(0)
        rc = r.watch(a, clock=clock, sleep=clock.sleep, state=state, get=lambda: "", free=lambda: 1.0,
                     seen_events=lambda *x: [], netdev=growing())
        self.assertEqual(rc, 1)
        with open(os.path.join(d, "watch.json")) as f:
            self.assertEqual(json.load(f)["stopped"], "STOP: signal SIGTERM")
        self.assertFalse(os.path.exists(os.path.join(d, "watch.json.tmp")))

    def test_sigint_is_handled_too(self):
        import signal
        with self.assertRaises(r.Stop) as e:
            r.on_signal(signal.SIGINT, None)
        self.assertEqual(str(e.exception), "STOP: signal SIGINT")


class RunScript(unittest.TestCase):
    """run.sh: its syntax, and the order that keeps the guard on whenever
    Lodestar runs."""

    def setUp(self):
        with open(os.path.join(HERE, "run.sh")) as f:
            self.src = f.read()

    def test_parses(self):
        import subprocess
        self.assertEqual(subprocess.run(["bash", "-n", os.path.join(HERE, "run.sh")]).returncode, 0)

    def test_the_trap_comes_before_the_guard_and_the_guard_before_lodestar(self):
        i = self.src.index
        self.assertLess(i("trap release EXIT"), i("host_guard_hold"))
        self.assertLess(i("held=1"), i("host_guard_hold"))
        self.assertLess(i('echo "ok guard_held"'), i("started=1"))
        self.assertLess(i("started=1"), i("docker compose"))
        self.assertLess(i("docker compose"), i("recovery.py\" watch"))

    def test_release_stops_lodestar_before_the_guard_goes(self):
        body = self.src[self.src.index("release() {"):self.src.index("trap release EXIT")]
        self.assertLess(body.index("stop_lodestar"), body.index("host_guard_release"))

    def test_it_refuses_once_a_backstop_has_fired(self):
        i = self.src.index
        self.assertLess(i("backstop-fired"), i("host_guard_hold"))
        self.assertIn('-e $PAUSED', self.src)
        self.assertIn(':-/etc/lodestar-bench/paused}', self.src)
        self.assertIn('! -s $REPORT/disk.log', self.src)

    def test_the_clock_starts_from_healthy(self):
        i = self.src.index
        self.assertIn("HEALTHY_WITHIN=1800", self.src)
        self.assertLess(i('healthy=$(date +%s)'), i("start=$((healthy + WARM_UP))"))

    def test_an_iptables_error_is_never_read_as_released(self):
        body = self.src[self.src.index("release() {"):self.src.index("trap release EXIT")]
        self.assertIn("! in=$(iptables -S INPUT", body)
        self.assertNotIn("| grep -q", body)

    def test_lodestar_never_pulls_and_never_touches_gluetun(self):
        self.assertIn("--pull never --no-deps lodestar", self.src)
        self.assertIn('== "$g0" ]] || { echo "fail gluetun_kept"', self.src)


    def test_only_the_sealed_copy_starts_and_only_a_crawl_is_timed(self):
        i = self.src.index
        self.assertLess(i('" seal '), i("host_guard_hold"))
        self.assertLess(i('" crawling '), i("start=$((healthy + WARM_UP))"))
        self.assertLess(i('unset "$name"'), i("export LODESTAR_IMAGE"))


def run_in(folder, script, *args, **env):
    """A script of this folder on stand-ins: Docker's answers come from files
    in `folder`, and every call is written down."""
    import subprocess
    return subprocess.run(["bash", os.path.join(HERE, script), *args], capture_output=True, text=True, timeout=60,
                          env={"PATH": folder + ":" + os.environ["PATH"], "RECOVERY_PAUSED": os.path.join(folder, "paused"), **env})


class NothingResumesTheLoop(unittest.TestCase):
    def test_no_script_and_no_step_removes_the_flag(self):
        for name in ("README.md", "prepare.sh", "run.sh"):
            with open(os.path.join(HERE, name)) as f:
                for line in f:
                    if "rm " in line:
                        self.assertNotIn("lodestar-bench", line, name)


class PrepareScript(unittest.TestCase):
    def setUp(self):
        with open(os.path.join(HERE, "prepare.sh")) as f:
            self.src = f.read()
        self.code = "\n".join(x for x in self.src.splitlines() if not x.lstrip().startswith("#"))

    def test_parses(self):
        import subprocess
        self.assertEqual(subprocess.run(["bash", "-n", os.path.join(HERE, "prepare.sh")]).returncode, 0)

    def test_the_order(self):
        steps = ['state-before.json" ||', "auth.json", "network create --internal", "{{.Internal}}", "docker run", "/healthz",
                 "/api/v1/setup", " settle ", 'docker stop -t 600 "$NAME" >/dev/null &&', 'state-after.json" ||', " prepared ",
                 "lodestar.pre-v*.db", " count ", " seal "]
        at = [self.code.index(x) if x != 'docker stop -t 600 "$NAME" >/dev/null &&' else self.code.rindex(x) for x in steps]
        self.assertEqual(at, sorted(at), list(zip(steps, at)))

    def test_it_runs_with_no_network_no_dht_and_no_scrape(self):
        self.assertEqual(self.code.count("docker run"), 1)
        self.assertEqual(self.code.count("network create"), 1)
        run = self.code[self.code.index("docker run"):self.code.index("prepare_started")]
        for part in ('--network "$NAME"', "--pull never", "--cap-drop ALL", "-e LODESTAR_DHT_ENABLED=false", "-e LODESTAR_SCRAPE_ENABLED=false"):
            self.assertIn(part, run)
        for part in ("-p ", "--publish", "witness"):
            self.assertNotIn(part, run)

    def test_it_refuses_a_fired_backstop_and_a_second_run(self):
        for file, said in (("backstop-fired", "fail not_fired"), ("disk.log", "fail not_fired"),
                           ("seal.json", "fail prepare_fresh"), ("state-before.json", "fail prepare_fresh")):
            d = tempfile.mkdtemp()
            for name in ("paused", file):
                with open(os.path.join(d, name), "w") as f:
                    f.write("x")
            got = run_in(d, "prepare.sh", d, d, "sha256:" + "a" * 64, "b" * 40, d, "6")
            self.assertEqual((got.returncode, got.stdout.strip()), (1, said), file)
        d = tempfile.mkdtemp()  # the loop isn't paused
        self.assertEqual(run_in(d, "prepare.sh", d, d, "sha256:" + "a" * 64, "b" * 40, d, "6").stdout.strip(), "fail not_fired")

    def test_run_refuses_a_copy_that_changed_and_another_image(self):
        image, d = "sha256:" + "a" * 64, tempfile.mkdtemp()
        data = os.path.join(d, "data")
        os.mkdir(data)
        for name in (os.path.join(data, "lodestar.db"), os.path.join(d, "paused")):
            with open(name, "w") as f:
                f.write("x")
        self.assertEqual(run_in(d, "run.sh", d, d, image).stdout.strip(), "fail copy_sealed")  # none yet
        with open(os.path.join(d, "seal.json"), "w") as f:
            f.write(json.dumps({"seal": r.seal(data, image)}) + "\n")
        self.assertTrue(run_in(d, "run.sh", d, d, image).stdout.startswith("ok copy_sealed"))
        self.assertEqual(run_in(d, "run.sh", d, d, "sha256:" + "b" * 64).stdout.strip(), "fail copy_sealed")
        os.utime(os.path.join(data, "lodestar.db"), (1, 1))
        self.assertEqual(run_in(d, "run.sh", d, d, image).stdout.strip(), "fail copy_sealed")


class Prepared(unittest.TestCase):
    def store(self, schema=27, **settings):
        db = os.path.join(tempfile.mkdtemp(), "lodestar.db")
        c = sqlite3.connect(db)
        c.execute("CREATE TABLE schema_migrations (version INTEGER)")
        c.execute("INSERT INTO schema_migrations VALUES (?)", (schema,))
        c.execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value ANY)")
        c.executemany("INSERT INTO settings VALUES (?, ?)", [(k.replace("__", "."), v) for k, v in settings.items()])
        c.commit()
        c.close()
        return db

    BEFORE = {"schema": 26, "core": 9, "rejudging": False, "feed": {}}
    AFTER = {"schema": 27, "core": 12, "rejudging": False, "feed": {}}

    def test_state_reads_the_settings(self):
        db = self.store(filter__core__judged=9, verify_feed__cursor="70", verify_feed__rest_until=0, other=1)
        self.assertEqual(r.state(db), {"schema": 27, "core": 9, "rejudging": False, "feed": {"cursor": 70, "rest_until": 0}})
        self.assertTrue(r.state(self.store(filter__core__judged=9, filter__core__pass=12))["rejudging"])

    def test_nothing_is_left_beside_a_wal_store_and_a_log_is_a_stop(self):
        db = self.store(filter__core__judged=12)
        c = sqlite3.connect(db)
        c.execute("PRAGMA journal_mode=WAL")
        c.execute("CREATE TABLE torrents (id INTEGER PRIMARY KEY, flags INTEGER, info_size INTEGER)")
        c.execute("CREATE TABLE import_quality (torrent_id INTEGER PRIMARY KEY, verification INTEGER)")
        c.commit()
        c.close()
        listed = sorted(os.listdir(os.path.dirname(db)))
        r.state(db)
        r.counts(db)
        self.assertEqual(sorted(os.listdir(os.path.dirname(db))), listed)
        c = sqlite3.connect(db)
        c.execute("INSERT INTO torrents VALUES (1, 0, 0)")
        c.commit()  # still open: its log is there
        for read in (r.state, r.counts):
            with self.assertRaises(r.Stop):
                read(db)
        self.assertEqual(r.counts(db, log_too=True)["torrents"], 1)
        c.close()

    def test_a_copy_that_is_not_ready_is_a_stop(self):
        r.check_prepared(self.BEFORE, self.AFTER, 27, 12)
        for change in ({"schema": 26}, {"core": 9}, {"core": None}, {"rejudging": True}, {"feed": {"cursor": 5}}):
            with self.assertRaises(r.Stop, msg=change):
                r.check_prepared(self.BEFORE, {**self.AFTER, **change}, 27, 12)

    def test_reads_this_repository_s_core_version(self):
        with open(os.path.join(HERE, "..", "..", "..", "..", "..", "crates", "filter", "src", "core.rs")) as f:
            self.assertGreaterEqual(r.core_version(f.read()), 11)
        with self.assertRaises(r.Stop):
            r.core_version("nothing")

    def test_the_log_gives_counts_only(self):
        log = ("2026 INFO pipeline.core_rejudge_started: x judged=0\n2026 INFO pipeline.core_rejudge_done: x\n"
               "2026 WARN pipeline.core_rejudge_stall_cleared: x\n")
        got = r.log_events("c", 5, run=lambda cmd, **kw: types.SimpleNamespace(returncode=0, stdout="", stderr=log))
        self.assertEqual(got, {"started": 1, "done": 1, "failed": 0, "stalled": 0})
        with self.assertRaises(r.Stop):
            r.log_events("c", 5, run=lambda cmd, **kw: types.SimpleNamespace(returncode=1, stdout="", stderr=""))

    def settle(self, looks, rejudge="yes", until=1e9):
        """`looks`: (events, index lag, running) a minute; the last one stays."""
        now = [0.0]

        def look():
            return looks[min(int(now[0] // 60), len(looks) - 1)]
        none = dict(started=0, done=0, failed=0, stalled=0)
        a = types.SimpleNamespace(until=until, rejudge=rejudge)
        return r.settle(a, clock=lambda: now[0], sleep=lambda s: now.__setitem__(0, now[0] + s),
                        seen=lambda: {**none, **look()[0]}, up=lambda: look()[2], lag=lambda: look()[1])

    def test_settles_once_judged_and_indexed_for_two_looks(self):
        run, done = {"started": 1}, {"started": 1, "done": 1}
        self.assertEqual(self.settle([(run, 0, True), (done, None, True), (done, 9, True), (done, 0, True)]), {"settled_s": 240})
        self.assertEqual(self.settle([(done, 0, True), (done, 3, True), (done, 0, True)]), {"settled_s": 180})
        self.assertEqual(self.settle([({}, 0, True)], rejudge="no"), {"settled_s": 60})

    def test_a_preparation_that_cannot_end_well_is_a_stop(self):
        run = {"started": 1}
        for looks, rejudge in (([(run, 0, True)], "yes"),                            # never done
                               ([({}, 0, True)], "yes"),                             # never started
                               ([({**run, "failed": 1}, 0, True)], "yes"),
                               ([({**run, "done": 1, "stalled": 1}, 0, True)], "yes"),
                               ([(run, 0, True)], "no"),                             # not due
                               ([({}, 0, False)], "no")):
            with self.assertRaises(r.Stop, msg=(looks, rejudge)):
                self.settle(looks, rejudge, until=600)

    def test_an_answer_that_does_not_come_is_waited_for_a_while(self):
        for failing, ends in ((3, True), (10 ** 6, False)):
            left, now = [failing], [0.0]

            def lag():
                left[0] -= 1
                if left[0] >= 0:
                    raise TimeoutError
                return 0
            a = types.SimpleNamespace(until=1e9, rejudge="yes")
            go = lambda: r.settle(a, clock=lambda: now[0], sleep=lambda s: now.__setitem__(0, now[0] + s),
                                  seen=lambda: dict(started=1, done=1, failed=0, stalled=0), up=lambda: True, lag=lag)
            if ends:
                self.assertEqual(go(), {"settled_s": 240})
            else:
                with self.assertRaises(r.Stop):
                    go()

    def test_signs_in_with_the_page_value_and_again_after_a_refusal(self):
        import http.server
        import threading
        calls, sessions = [], []

        class Server(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def answer(self, code, body, **headers):
                self.send_response(code)
                for k, v in headers.items():
                    self.send_header(k.replace("_", "-"), v)
                self.end_headers()
                self.wfile.write(json.dumps(body).encode())

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                calls.append((self.path, self.headers["X-Lodestar-Page"], body))
                sessions.append("s%d" % len(sessions))
                self.answer(200, {"page_value": "p-" + sessions[-1]}, Set_Cookie="lodestar_session=%s; HttpOnly" % sessions[-1])

            def do_GET(self):
                calls.append((self.path, self.headers["X-Lodestar-Page"], self.headers["Cookie"]))
                ended = len([c for c in calls if c[0].endswith("stats")]) == 2
                self.answer(401, {}) if ended else self.answer(200, {"index_lag_s": 7})
        srv = http.server.HTTPServer(("127.0.0.1", 0), Server)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            api = r.Api("http://127.0.0.1:%d" % srv.server_port, "pw")
            self.assertEqual(api.lag(), 7)
            with self.assertRaises(OSError):
                api.lag()
            self.assertEqual(api.lag(), 7)
        finally:
            srv.shutdown()
            srv.server_close()
        login = ("/api/v1/login", "none", {"password": "pw"})
        self.assertEqual(calls, [login, ("/api/v1/stats", "p-s0", "lodestar_session=s0"), ("/api/v1/stats", "p-s0", "lodestar_session=s0"),
                                 login, ("/api/v1/stats", "p-s1", "lodestar_session=s1")])

    def test_the_seal_sees_every_change(self):
        image = "sha256:" + "a" * 64
        d = tempfile.mkdtemp()
        os.makedirs(os.path.join(d, "index", "sub"))
        a, b = os.path.join(d, "lodestar.db"), os.path.join(d, "index", "sub", "x")
        for path in (a, b):
            with open(path, "w") as f:
                f.write("abc")
            os.utime(path, (100, 100))
        first = r.seal(d, image)
        with open(a) as f:
            f.read()
        self.assertEqual(r.seal(d, image), first)  # reading changes nothing
        self.assertNotEqual(r.seal(d, "sha256:" + "b" * 64), first)

        def undo(change, back):
            change()
            self.assertNotEqual(r.seal(d, image), first)
            back()
        undo(lambda: os.utime(b, (100, 101)), lambda: os.utime(b, (100, 100)))
        undo(lambda: os.chmod(b, 0o600), lambda: os.chmod(b, 0o644))
        self.assertEqual(r.seal(d, image), first)
        for change in (lambda: open(os.path.join(d, "lodestar.db-shm"), "w").close(), lambda: os.rename(b, b + "2"),
                       lambda: os.symlink("/", os.path.join(d, "index", "link")), lambda: os.remove(a)):
            before = r.seal(d, image)
            change()
            self.assertNotEqual(r.seal(d, image), before)
        with self.assertRaises(r.Stop):
            r.seal(os.path.join(d, "none"), image)


class Crawling(unittest.TestCase):
    @staticmethod
    def page(nodes=50, max_id=9, tcp=0, utp=0):
        out = ["# TYPE lodestar_dht_routing_nodes gauge"]
        if nodes is not None:
            out.append("lodestar_dht_routing_nodes %d" % nodes)
        out += ["lodestar_verify_feed_max_id %d" % max_id, 'lodestar_fetch_attempts_total{transport="tcp"} %d' % tcp,
                'lodestar_fetch_attempts_total{transport="utp"} %d' % utp]
        return "\n".join(out)

    def run_it(self, pages, env=("TZ=Etc/UTC",), events=None, up=True):
        now = [0.0]
        a = types.SimpleNamespace(until=600, container="lodestar", since=0)
        r.crawling(a, clock=lambda: now[0], sleep=lambda s: now.__setitem__(0, now[0] + s),
                   seen=lambda: events or {"started": 0}, up=lambda: up, env=lambda: list(env),
                   get=lambda: pages[min(int(now[0] // 30), len(pages) - 1)])
        return now[0]

    def test_a_crawl_is_nodes_a_walk_and_rising_fetches(self):
        self.assertEqual(self.run_it([self.page(nodes=0, tcp=3), self.page(tcp=3), self.page(tcp=3), self.page(tcp=3, utp=1)]), 90)

    def test_what_does_not_crawl_is_a_stop(self):
        rising = [self.page(tcp=n) for n in range(30)]
        self.run_it(rising)
        for kw in (dict(pages=[self.page()]),                                    # held or paused
                   dict(pages=[self.page(tcp=5)]),                               # nothing new
                   dict(pages=[self.page(nodes=0, tcp=n) for n in range(30)]),
                   dict(pages=[self.page(nodes=None, tcp=n) for n in range(30)]),
                   dict(pages=[self.page(max_id=0, tcp=n) for n in range(30)]),
                   dict(pages=rising, events={"started": 1}),
                   dict(pages=rising, up=False),
                   dict(pages=rising, env=["LODESTAR_DHT_ENABLED=false"]),
                   dict(pages=rising, env=["LODESTAR_SCRAPE_ENABLED=false"])):
            with self.assertRaises(r.Stop, msg=kw):
                self.run_it(**kw)


class Args(unittest.TestCase):
    def test_start_must_come_before_until(self):
        with self.assertRaises(SystemExit):
            r.args(["watch", "--until", "10", "--start", "20", "--out", "x", "--stack", "y"])

    def test_count_prints_a_fixed_stop_with_no_path(self):
        import contextlib
        import io
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = r.main(["count", os.path.join(tempfile.mkdtemp(), "none.db")])
        self.assertEqual(rc, 1)
        self.assertEqual(json.loads(buf.getvalue()), {"stopped": "STOP: no store file"})


if __name__ == "__main__":
    unittest.main()
