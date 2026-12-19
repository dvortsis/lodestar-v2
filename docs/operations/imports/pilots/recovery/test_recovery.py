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
        self.assertIn('-e /etc/lodestar-bench/paused', self.src)
        self.assertIn('! -s $REPORT/disk.log', self.src)

    def test_the_clock_starts_from_healthy(self):
        i = self.src.index
        self.assertIn("HEALTHY_WITHIN=$((6 * 3600))", self.src)
        self.assertLess(i('healthy=$(date +%s)'), i("start=$((healthy + WARM_UP))"))

    def test_an_iptables_error_is_never_read_as_released(self):
        body = self.src[self.src.index("release() {"):self.src.index("trap release EXIT")]
        self.assertIn("! in=$(iptables -S INPUT", body)
        self.assertNotIn("| grep -q", body)

    def test_lodestar_never_pulls_and_never_touches_gluetun(self):
        self.assertIn("--pull never --no-deps lodestar", self.src)
        self.assertIn('== "$g0" ]] || { echo "fail gluetun_kept"', self.src)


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
