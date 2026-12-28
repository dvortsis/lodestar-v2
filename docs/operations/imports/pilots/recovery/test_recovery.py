"""Tests for recovery.py and run.sh. Run with `python3 -I test_recovery.py` in
this folder (README "Files")."""
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import types
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)  # -I leaves the script's own folder off the path
import recovery as r  # noqa: E402


def folder():
    """A new folder, gone when the tests end."""
    d = os.path.realpath(tempfile.mkdtemp())
    unittest.addModuleCleanup(shutil.rmtree, d)
    return d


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
        d = folder()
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
        d = folder()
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
        d = folder()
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
        d = folder()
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
            r.counts(os.path.join(folder(), "none.db"))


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
        d = folder()
        with open(os.path.join(d, "watch.json"), "w") as f:
            json.dump({"stopped": "STOP: 203.0.113.7 replied"}, f)
        out, rc = r.build(d)
        self.assertEqual(rc, 1)
        self.assertEqual(json.loads(out), {"withheld": 1})

    def test_build_skips_a_cut_last_line_only(self):
        d = folder()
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
        d = folder()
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
        d = folder()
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
        self.assertLess(body.index("lodestar_down"), body.index("host_guard_release"))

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


# Stand-ins for what the scripts call, for one folder. `knobs.json` holds what
# they answer, `calls` every call, `state.json` the containers and the firewall.
STAND_IN = r"""#!%(python)s
import json, os, sqlite3, sys
HERE = os.path.dirname(os.path.realpath(__file__))
me, args = os.path.basename(sys.argv[0]), sys.argv[1:]
knobs = json.load(open(HERE + "/knobs.json"))
state = json.load(open(HERE + "/state.json"))
with open(HERE + "/calls", "a") as f:
    f.write(json.dumps([me] + args + (["env:" + k for k in sorted(os.environ) if k.startswith("LODESTAR_")] if "compose" in args else [])) + "\n")


def done(code=0, out=""):
    json.dump(state, open(HERE + "/state.json", "w"))
    if out != "":
        print(out)
    sys.exit(code)


def docker():
    box = state["boxes"]
    if args[:2] == ["image", "inspect"]:
        done(0, knobs["label"])
    if args[0] == "network":
        if args[1] == "inspect":
            done(0, knobs["internal"])
        state["networks"] = [args[-1]] if args[1] == "create" else []
        done()
    if args[0] == "run":
        name = args[args.index("--name") + 1]
        box[name] = {"running": knobs["stays_up"], "exit": 0}
        data = args[args.index("-v") + 1].rpartition(":")[0]
        c = sqlite3.connect(data + "/lodestar.db")
        if knobs["log_left"]:
            c.execute("PRAGMA journal_mode = WAL")
        c.execute("INSERT INTO schema_migrations VALUES (27)")
        c.execute("UPDATE settings SET value = ? WHERE key = 'filter.core.judged'", (knobs["judged"],))
        if knobs["feeder_moves"]:
            c.execute("INSERT INTO settings VALUES ('verify_feed.cursor', 5)")
        open(data + "/lodestar.pre-v27.db", "w").close()
        c.commit()
        if knobs["log_left"]:  # as a server that exits with a connection open
            json.dump(state, open(HERE + "/state.json", "w"))
            sys.stdout.flush()
            os._exit(0)
        c.close()
        done()
    if args[0] == "compose":
        if knobs["compose_fails"]:
            done(1)
        box["lodestar"] = {"running": True, "exit": 0}
        if knobs["gluetun_replaced"]:
            box["gluetun"]["id"] = "other"
        done()
    if args[0] in ("stop", "kill"):
        if args[-1] in box and not (args[-1] == "lodestar" and (knobs["never_stops"] or knobs["only_kill"] and args[0] == "stop")):
            box[args[-1]].update(running=False, exit=knobs["exit"])
        done(0 if args[-1] in box else 1)
    if args[0] == "rm":
        done(0 if box.pop(args[-1], None) else 1)
    if args[0] == "logs":
        said = [] if knobs["no_token"] else ["enter setup token AAAA-BBBB-CCCC-DDDD"]
        if knobs["clean"] and not box[args[-1]]["running"]:
            said.append("INFO app.stopped_cleanly: stopped cleanly")
        done(0, "\n".join(said))
    if args[0] == "inspect":
        if knobs["docker_gone"]:
            print("cannot connect: no such file or directory", file=sys.stderr)
            done(1)
        name, what = args[-1], args[args.index("-f") + 1]
        if name not in box:
            print("Error: No such container: " + name, file=sys.stderr)
            done(1)
        b = box[name]
        for part, answer in (("ExitCode", b["exit"]), ("Running", str(b["running"]).lower()), ("Health", b.get("health", "")),
                             ("NetworkMode", knobs["network_mode"]), ("State.Pid", {"gluetun": 11, "lodestar": knobs["lodestar_pid"]}.get(name)),
                             (".Id", b.get("id", name)), ("Networks", "192.0.2.9")):
            if part in what:
                done(0, answer)
    done(9)


def curl():
    url = [a for a in args if a.startswith("http")][0]
    if url.endswith("/healthz"):
        done(0, "200" if knobs["healthy"] else "000")
    if url.endswith("/notice"):
        done(0, json.dumps({"version": knobs["notice"]}))
    state["setup"] = json.loads(sys.stdin.read())
    done(0, knobs["setup"])


def iptables():
    rules = state["rules"]
    table = args[args.index("-t") + 1] if "-t" in args else "filter"
    rest = args[2:] if "-t" in args else args
    key, spec = table + " " + rest[1], " ".join(rest[2:])
    if rest[0] == "-S":
        done(0, "\n".join("-A %%s %%s" %% (rest[1], x) for x in rules.get(key, [])))
    if rest[0] == "-I":
        rules.setdefault(key, [])
        if not knobs["guard_fails"]:
            rules[key].insert(0, spec.partition(" ")[2])
        done()
    if rest[0] == "-C":
        done(0 if spec in rules.get(key, []) else 1)
    if rest[0] == "-D":
        old = rules.get(key, [])
        if spec.isdigit():
            old.pop(int(spec) - 1)
        elif spec in old:
            old.remove(spec)
        else:
            done(1)
        done()
    done(9)


def python3():
    # recovery.py itself, but for the two commands that wait on a server.
    if len(args) > 2 and args[2] in ("settle", "crawling", "watch"):
        code, out = knobs[args[2]]
        done(code, json.dumps(out) if out else "")
    os.execv(%(python)r, [%(python)r] + args)


{"docker": docker, "curl": curl, "iptables": iptables, "python3": python3,
 "systemctl": lambda: done(0, knobs["units"].get(args[-1], "active" if args[-1].startswith("recovery-") else "inactive")),
 "git": lambda: done(0, knobs["source"]), "sleep": done}[me]()
"""
IMAGE, COMMIT = "sha256:" + "a" * 64, "b" * 40


class Bench:
    """One folder with the stack, the report folder and the stand-ins."""

    def __init__(self, **knobs):
        self.d = folder()
        self.bin, self.stack, self.report = (os.path.join(self.d, x) for x in ("bin", "stack", "report"))
        source = os.path.join(self.d, "source")
        for x in (self.bin, os.path.join(self.stack, "prepared"), os.path.join(self.stack, "secrets"), self.report,
                  os.path.join(source, "crates", "store", "src"), os.path.join(source, "crates", "filter", "src"),
                  os.path.join(self.d, "proc", "11", "ns"), os.path.join(self.d, "proc", "12", "ns")):
            os.makedirs(x)
        self.source = source
        shutil.copy(os.path.join(HERE, *[".."] * 5, "infra", "fleet", "steps", "vm", "block-lib.sh"), self.stack)
        self.knobs = dict(label=COMMIT, source=COMMIT, internal="true", stays_up=True, judged=12, feeder_moves=False, exit=0, log_left=False,
                          no_token=False, healthy=True, notice=6, setup="200", units={}, compose_fails=False, gluetun_replaced=False,
                          never_stops=False, only_kill=False, clean=True, docker_gone=False, network_mode="container:gluetun", lodestar_pid=11, guard_fails=False,
                          settle=[0, {"settled_s": 5, "rejudge_failed": 1, "rejudge_stalled": 0}], crawling=[0, {"crawling": True}],
                          watch=[0, {}])
        self.set(**knobs)
        self.write("state.json", {"boxes": {"gluetun": {"id": "gluetun", "running": True, "exit": 0, "health": "healthy"}}, "rules": {}})
        with open(os.path.join(self.bin, "stand-in"), "w") as f:
            f.write(STAND_IN % {"python": sys.executable})
        os.chmod(f.name, 0o755)
        for name in ("docker", "curl", "iptables", "python3", "systemctl", "git", "sleep"):
            os.symlink("stand-in", os.path.join(self.bin, name))
        for name, text in ((os.path.join(self.d, "paused"), ""), (os.path.join(self.d, "proc", "11", "ns", "net"), ""),
                           (os.path.join(self.d, "proc", "12", "ns", "net"), ""),
                           (os.path.join(source, "crates", "store", "src", "schema.rs"), "    (26, V26),\n    (27, V27),\n"),
                           (os.path.join(source, "crates", "filter", "src", "core.rs"), "pub const CORE_VERSION: i64 = 12;\n"),
                           (os.path.join(self.stack, "secrets", "wg0.conf"), "[Peer]\nEndpoint = 192.0.2.7:1337\n"),
                           (os.path.join(self.stack, "prepared", "auth.json"), "{}")):
            with open(name, "w") as f:
                f.write(text)
        c = sqlite3.connect(os.path.join(self.stack, "prepared", "lodestar.db"))
        c.executescript("CREATE TABLE schema_migrations (version INTEGER); INSERT INTO schema_migrations VALUES (26);"
                        "CREATE TABLE settings (key TEXT PRIMARY KEY, value ANY); INSERT INTO settings VALUES ('filter.core.judged', 9);"
                        "CREATE TABLE torrents (id INTEGER PRIMARY KEY, flags INTEGER, info_size INTEGER);"
                        "CREATE TABLE import_quality (torrent_id INTEGER PRIMARY KEY, verification INTEGER);")
        c.close()

    def write(self, name, what):
        with open(os.path.join(self.bin, name), "w") as f:
            json.dump(what, f)

    def set(self, **knobs):
        self.knobs.update(knobs)
        self.write("knobs.json", self.knobs)

    def state(self):
        with open(os.path.join(self.bin, "state.json")) as f:
            return json.load(f)

    def calls(self):
        with open(os.path.join(self.bin, "calls")) as f:
            return [json.loads(x) for x in f]

    def has(self, *path):
        return os.path.lexists(os.path.join(self.d, *path))

    def touch(self, *path, text="x"):
        with open(os.path.join(self.d, *path), "w") as f:
            f.write(text)

    def start(self, script, *args, **env):
        return subprocess.Popen(
            ["bash", os.path.join(HERE, script), self.stack, self.report, *(args or (IMAGE,))], text=True,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, umask=0o022,
            env={"PATH": self.bin + ":" + os.environ["PATH"], "RECOVERY_PAUSED": os.path.join(self.d, "paused"),
                 "DATA_UID": str(os.getuid()), "PROC_ROOT": os.path.join(self.d, "proc"), **env})

    def run(self, script, *args, **env):
        p = self.start(script, *args, **env)
        out, self.err = p.communicate(timeout=90)
        self.code = p.returncode
        return out.split("\n")[:-1]

    def prepare(self):
        return self.run("prepare.sh", IMAGE, COMMIT, self.source, "6")

    def ready(self):
        """Prepared, sealed, and the crawl's copy made."""
        assert "ok sealed" in self.prepare(), "the preparation's own test says why"
        assert self.run("crawl-copy.sh") == ["ok crawl_copy"], self.err
        return self


class NothingResumesTheLoop(unittest.TestCase):
    def test_no_script_and_no_step_removes_the_flag(self):
        for name in ("README.md", "prepare.sh", "crawl-copy.sh", "run.sh"):
            with open(os.path.join(HERE, name)) as f:
                for line in f:
                    if "rm " in line:
                        self.assertNotIn("lodestar-bench", line, name)


class PauseCommands(unittest.TestCase):
    """The README's step 1 writes the commands that pause testerbox and bring it
    back. They run here as written, with stand-ins that only note their calls."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.rr, self.bin, self.calls = (os.path.join(tmp.name, n) for n in ("rr", "bin", "calls"))
        os.mkdir(self.rr)
        os.mkdir(self.bin)
        note = '#!/bin/sh\necho "${0##*/} $*" >> "%s"\n' % self.calls
        listed = 'case "$1" in list-timers) echo "Thu - - - apt-daily.timer apt-daily.service" ;; esac\n'
        for name, more in (("systemctl", listed), ("systemd-run", ""), ("docker", ""),
                           ("df", 'printf "Avail\\n%s\\n" "$FREE"\n')):
            path = os.path.join(self.bin, name)
            with open(path, "w") as f:
                f.write(note + more)
            os.chmod(path, 0o755)
        with open(os.path.join(HERE, "README.md")) as f:
            blocks = re.findall(r"```sh\n(.*?)```", f.read(), re.S)
        self.sh([b for b in blocks if 'cat > "$RR/hold.sh"' in b][0])

    def sh(self, script, *args, free="100G"):
        open(self.calls, "w").close()
        x = subprocess.run(["bash", "-c", script, "_", *args], capture_output=True, text=True,
                           env={"PATH": self.bin + ":/usr/bin:/bin", "RR": self.rr, "FREE": free})
        self.assertEqual((x.returncode, x.stderr), (0, ""))
        with open(self.calls) as f:
            return f.read()

    def run_one(self, name, *args, **kw):
        return self.sh('/bin/sh "$RR/$1" $2', name, *args, **kw)

    def brings_back(self, calls):
        """The part and its container stopped first, the update timer last."""
        at = [calls.find(x) for x in ("systemctl stop recovery-prepare.service recovery-run.service",
                                      "docker stop -t 60 lodestar recovery-prepare",
                                      "systemctl stop recovery-stop.timer recovery-disk.timer",
                                      "systemctl start apt-daily.timer\n")]
        return -1 not in at and at == sorted(at)

    def test_hold_sets_both_timers_and_stops_the_updates(self):
        calls = self.run_one("hold.sh", "30")
        self.assertIn("--on-active=30h --unit=recovery-stop /bin/sh %s/backstop.sh" % self.rr, calls)
        self.assertIn("--unit=recovery-disk /bin/sh %s/disk.sh" % self.rr, calls)
        self.assertIn("systemctl stop apt-daily.timer apt-daily-upgrade.timer", calls)

    def test_back_starts_only_what_ran_before(self):
        self.assertIn("systemctl start apt-daily.timer\n", self.run_one("back.sh"))
        open(os.path.join(self.rr, "timers"), "w").close()
        self.assertNotIn("systemctl start", self.run_one("back.sh"))

    def test_the_backstop_stops_the_part_and_brings_testerbox_back(self):
        self.assertTrue(self.brings_back(self.run_one("backstop.sh")))
        self.assertTrue(os.path.exists(os.path.join(self.rr, "backstop-fired")))

    def test_the_disk_watch_stops_only_under_its_floor(self):
        log = os.path.join(self.rr, "disk.log")
        self.assertNotIn("stop", self.run_one("disk.sh", free="75G"))
        self.assertFalse(os.path.exists(log))
        for free in ("74G", "-"):
            self.assertTrue(self.brings_back(self.run_one("disk.sh", free=free)), free)
        self.assertGreater(os.path.getsize(log), 0)


class OneMoreStart(unittest.TestCase):
    """The README's block for the one new start, run as written."""
    FAILED = "ok copy_sealed\nok guard_held\nok lodestar_started\nfail lodestar_healthy\nok lodestar_stopped\nok guard_released\n"

    def bench(self, log=FAILED, age=60, **units):
        d = folder()
        for x in ("bin", "S/src/P", "RR"):
            os.makedirs(os.path.join(d, x))

        def put(name, text, mode=0o644):
            with open(os.path.join(d, name), "w") as f:
                f.write(text)
            os.chmod(os.path.join(d, name), mode)
        put("bin/systemctl", '#!/bin/sh\n[ "$1" = is-active ] || exit 0\nshift\nfor u; do case $u in %s) echo activating ;; *) echo inactive ;; esac; done\nexit 3\n'
            % (units.get("busy") or "none"), 0o755)
        put("bin/docker", '#!/bin/sh\necho "docker $*" >> "%s/calls"\n' % d, 0o755)
        for name in ("hold", "back"):
            put("RR/%s.sh" % name, 'echo "%s $*" >> "%s/calls"\n' % (name, d))
        put("S/src/P/crawl-copy.sh", 'echo "copy" >> "%s/calls"; echo "ok crawl_copy"\n' % d)
        if age is not None:
            put("RR/ready", "")
            os.utime(os.path.join(d, "RR/ready"), (time.time() - age,) * 2)
        for name, text in (("run.log", log), ("leak1.log", "x"), ("image-id", IMAGE)):
            put("RR/" + name, text)
        return d

    def block(self, d):
        with open(os.path.join(HERE, "README.md")) as f:
            part = f.read().split("### One more start")[1].split("\n### ")[0]
        block = re.findall(r"```sh\n(.*?)```", part, re.S)[0]
        open(os.path.join(d, "calls"), "w").close()
        x = subprocess.run(["bash", "-c", block], capture_output=True, text=True, timeout=30, env={
            "PATH": os.path.join(d, "bin") + ":/usr/bin:/bin", "S": os.path.join(d, "S"), "RR": os.path.join(d, "RR"), "P": "P"})
        return x.stdout, r.read(os.path.join(d, "calls")).splitlines()

    def test_it_pauses_testerbox_then_makes_a_new_copy(self):
        d = self.bench()
        out, calls = self.block(d)
        self.assertEqual(calls, ["hold 29", "docker rm lodestar", "copy"], out)
        self.assertIn("the one new start", out)
        self.assertEqual(sorted(os.listdir(os.path.join(d, "RR", "first-start"))), ["leak1.log", "run.log"])

    def test_it_works_once(self):
        d = self.bench()
        self.block(d)
        shutil.copy(os.path.join(d, "RR", "first-start", "run.log"), os.path.join(d, "RR"))
        out, calls = self.block(d)
        self.assertIn("used already: stop", out)
        self.assertEqual(calls, ["hold 29", "back "])

    RAN = ("lodestar_running", "lodestar_healthy", "lodestar_crawling")
    AHEAD = ("endpoint_valid", "gluetun_present", "gluetun_healthy", "data_dirs")

    def test_every_fail_line_of_run_sh_is_a_stop_but_seven(self):
        names = set(re.findall(r"fail (\w+)", r.read(os.path.join(HERE, "run.sh"))))
        self.assertLessEqual({*self.RAN, *self.AHEAD, "network_parent", "gluetun_kept", "lodestar_started", "guard_held", "watch"}, names)
        for name in sorted(names):
            log = self.FAILED.replace("lodestar_healthy", name)
            if name in self.AHEAD:
                log = "ok copy_sealed\nok guard_held\nfail %s\nok guard_released\n" % name
            with self.subTest(name):
                self.assertEqual("copy" in self.block(self.bench(log))[1], name in self.RAN + self.AHEAD)

    def test_what_may_not_start_again(self):
        for log in ("", "ok copy_sealed\nok guard_held\nfail gluetun_healthy\n", self.FAILED + "fail guard_released\n",
                    self.FAILED.replace("ok lodestar_stopped\n", ""), self.FAILED.replace("fail lodestar_healthy\n", "")):
            d = self.bench(log)
            out, calls = self.block(d)
            self.assertIn("no new start: stop", out, log)
            self.assertEqual(calls, ["hold 29", "back "], log)
            self.assertFalse(os.path.exists(os.path.join(d, "RR", "first-start")))
        for age in (9001, None):  # too long since step 4, or no mark of it
            self.assertIn("no new start: stop", self.block(self.bench(age=age))[0])
        for name in ("backstop-fired", "disk.log"):
            d = self.bench()
            with open(os.path.join(d, "RR", name), "w") as f:
                f.write("x")
            self.assertIn("no new start: stop", self.block(d)[0], name)

    def test_it_waits_for_the_updates_and_is_not_spent(self):
        d = self.bench(busy="apt-daily.service")
        out, calls = self.block(d)
        self.assertIn("wait", out)
        self.assertEqual(calls, ["hold 29"])
        self.assertFalse(os.path.exists(os.path.join(d, "RR", "first-start")))


class Limits(unittest.TestCase):
    def test_the_scripts_hold_the_sheet_s_time_limits(self):
        for name, limits in (("prepare.sh", ["HEALTHY_WITHIN=$((6 * 3600))", "SETTLED_WITHIN=$((24 * 3600))"]),
                             ("run.sh", ["HEALTHY_WITHIN=1800", "CRAWLING_WITHIN=600", "WARM_UP=1800", "MEASURED=86400"])):
            with open(os.path.join(HERE, name)) as f:
                lines = f.read().splitlines()
            for x in limits:
                self.assertIn(x, lines, name)


class PrepareScript(unittest.TestCase):
    def setUp(self):
        with open(os.path.join(HERE, "prepare.sh")) as f:
            self.src = f.read()
        self.code = "\n".join(x for x in self.src.splitlines() if not x.lstrip().startswith("#"))

    def test_parses(self):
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


class PrepareRuns(unittest.TestCase):
    """prepare.sh on the stand-ins: what it leaves, and that every check of
    its own ends it without a seal."""

    def test_the_whole_preparation(self):
        b = Bench()
        out = b.prepare()
        self.assertEqual([x for x in out if x.startswith("ok ")],
                         ["ok prepare_healthy", "ok setup_done", "ok settled", "ok prepared", "ok sealed"], b.err)
        self.assertIn("count rejudge_failed 1", out)
        self.assertEqual(b.code, 0)
        self.assertEqual(sorted(os.listdir(os.path.join(b.stack, "prepared"))), ["lodestar.db"])  # no sign-in, no snapshot
        self.assertFalse(b.has("stack", "prepare"))  # the password's folder
        self.assertEqual((list(b.state()["boxes"]), b.state()["networks"]), (["gluetun"], []))
        setup = b.state()["setup"]
        self.assertEqual((setup["token"], setup["notice_version"]), ("AAAA-BBBB-CCCC-DDDD", 6))
        self.assertRegex(setup["password"], "^[0-9a-f]{48}$")
        run = [c for c in b.calls() if c[:2] == ["docker", "run"]][0]
        for pair in (["--network", "recovery-prepare"], ["--dns", "127.0.0.1"], ["-e", "LODESTAR_DHT_ENABLED=false"],
                     ["-e", "LODESTAR_SCRAPE_ENABLED=false"], ["--pull", "never"], ["--cap-drop", "ALL"]):
            self.assertIn(pair, [run[i:i + 2] for i in range(len(run))])

    def test_a_log_left_by_a_clean_stop_is_written_into_the_store(self):
        b = Bench(log_left=True)
        self.assertEqual(b.prepare()[-1], "ok sealed", b.err)
        self.assertEqual(sorted(os.listdir(os.path.join(b.stack, "prepared"))), ["lodestar.db"])
        with open(os.path.join(b.report, "fold.json")) as f:
            self.assertEqual(json.load(f), {"folded": True})

    def test_every_check_ends_it_without_a_seal(self):
        cases = {
            "image_commit": dict(label="c" * 40), "source_commit": dict(source="c" * 40), "network_internal": dict(internal="false"),
            "updates_paused": dict(units={"apt-daily-upgrade.timer": "active"}), "prepare_running": dict(stays_up=False, healthy=False),
            "notice_version": dict(notice=7), "setup_token": dict(no_token=True), "setup_done": dict(setup="409"),
            "settled": dict(settle=[1, {"stopped": "STOP: x"}]), "prepare_stopped": dict(exit=137), "prepared": dict(judged=9),
        }
        for name, knobs in list(cases.items()) + [("updates_paused", dict(units={"apt-daily.service": "activating"})),
                                                  ("backstop_set", dict(units={"recovery-stop.timer": "inactive"})),
                                                  ("backstop_set", dict(units={"recovery-disk.timer": "inactive"})),
                                                  ("prepare_stopped", dict(clean=False)), ("prepared", dict(feeder_moves=True))]:
            with self.subTest(name, **knobs):
                b = Bench(**knobs)
                out = b.prepare()
                self.assertIn("fail " + name, out, b.err)
                self.assertNotIn("ok sealed", out)
                self.assertNotEqual(b.code, 0)
                self.assertFalse(b.has("report", "seal.json"))
                self.assertFalse(b.has("stack", "prepare"))
                self.assertEqual((list(b.state()["boxes"]), b.state().get("networks", [])), (["gluetun"], []))
                if name in ("prepared", "settled", "prepare_stopped"):
                    self.assertTrue(b.has("stack", "prepared", "lodestar.pre-v27.db"))  # it goes last

    def test_a_changed_notice_is_never_accepted(self):
        b = Bench(notice=7)
        self.assertIn("count notice_version_served 7", b.prepare())
        self.assertNotIn("setup", b.state())

    def test_a_file_of_another_owner_is_a_stop(self):
        if os.getuid() != 0:
            self.skipTest("needs root to give a file away")
        b = Bench()
        b.touch("stack", "prepared", "x")
        os.chown(os.path.join(b.stack, "prepared", "x"), 1, 1)
        self.assertIn("fail data_owner", b.prepare())
        self.assertFalse(b.has("report", "seal.json"))

    def test_a_signal_cleans_up(self):
        import signal
        b = Bench(healthy=False)
        p = b.start("prepare.sh", IMAGE, COMMIT, b.source, "6")
        for _ in range(3000):
            if "recovery-prepare" in json.dumps(b.calls() if b.has("bin", "calls") else []) and b.has("stack", "prepare"):
                break
            time.sleep(0.01)
        p.send_signal(signal.SIGTERM)
        p.communicate(timeout=60)
        self.assertEqual(p.returncode, 143)
        self.assertFalse(b.has("stack", "prepare"))

    def test_it_refuses_a_fired_backstop_and_a_second_run(self):
        for path, said in ((("report", "backstop-fired"), "not_fired"), (("report", "disk.log"), "not_fired"),
                           (("report", "seal.json"), "prepare_fresh"), (("report", "state-before.json"), "prepare_fresh"),
                           (("stack", "prepare"), "prepare_fresh")):
            b = Bench()
            b.touch(*path)
            self.assertEqual(b.prepare(), ["fail " + said])
        b = Bench()
        os.remove(os.path.join(b.d, "paused"))
        self.assertEqual(b.prepare(), ["fail not_fired"])


class CrawlCopy(unittest.TestCase):
    def test_a_new_copy_each_time_and_the_prepared_one_unchanged(self):
        b = Bench().ready()
        b.touch("stack", "data", "lodestar.db-wal")
        os.makedirs(os.path.join(b.stack, "witness"))
        b.touch("stack", "witness", "old")
        self.assertEqual(b.run("crawl-copy.sh"), ["ok crawl_copy"], b.err)
        self.assertFalse(b.has("stack", "data", "lodestar.db-wal") or b.has("stack", "witness"))
        with open(os.path.join(b.report, "seal.json")) as f:
            seal = json.load(f)["seal"]
        self.assertEqual([r.seal(os.path.join(b.stack, x), IMAGE) for x in ("prepared", "data")], [seal, seal])

    def test_what_is_not_the_sealed_one_is_never_copied(self):
        b = Bench().ready()
        b.touch("stack", "data", "mine")
        b.touch("stack", "prepared", "more")
        self.assertEqual(b.run("crawl-copy.sh"), ["fail prepared_sealed"])
        self.assertTrue(b.has("stack", "data", "mine"))

    def test_a_copy_that_is_not_whole_is_a_stop(self):
        b = Bench().ready()
        os.remove(os.path.join(b.stack, "data", "lodestar.db"))
        for body, said in (("#!/bin/sh\nexit 1\n", "copied"), ('#!/bin/sh\nmkdir "$5"\n', "copy_sealed")):
            b.touch("bin", "cp", text=body)
            os.chmod(os.path.join(b.bin, "cp"), 0o755)
            self.assertEqual(b.run("crawl-copy.sh"), ["fail " + said], b.err)

    def test_nothing_may_run_on_it(self):
        for name in ("lodestar", "recovery-prepare"):
            b = Bench().ready()
            state = b.state()
            state["boxes"][name] = {"running": True, "exit": 0}
            b.write("state.json", state)
            self.assertEqual(b.run("crawl-copy.sh"), ["fail nothing_runs"])
        b = Bench().ready()
        b.set(docker_gone=True)
        self.assertEqual(b.run("crawl-copy.sh"), ["fail docker_answers"])


class RunRuns(unittest.TestCase):
    """run.sh on the stand-ins, with the fleet's own block-lib.sh."""

    @staticmethod
    def guard(b):
        return [x for x in b.state()["rules"].values() if x]

    def test_the_whole_run(self):
        b = Bench().ready()
        out = b.run("run.sh", LODESTAR_DHT_ENABLED="false", LODESTAR_DHT_UTP="false")
        self.assertEqual([x for x in out if not x.startswith("count")],
                         ["ok copy_sealed", "ok guard_held", "ok lodestar_started", "ok lodestar_healthy", "ok lodestar_crawling",
                          "ok watch", "ok lodestar_stopped", "ok guard_released"], b.err)
        self.assertEqual(b.code, 0)
        compose = [c for c in b.calls() if c[:2] == ["docker", "compose"]][0]
        self.assertEqual([x for x in compose if x.startswith("env:")], ["env:LODESTAR_GLUETUN_RESTART", "env:LODESTAR_IMAGE"])
        self.assertEqual(self.guard(b), [])
        times = [int(r.read(os.path.join(b.report, x))) for x in ("healthy", "start", "until")]
        self.assertEqual([times[1] - times[0], times[2] - times[1]], [1800, 86400])

    def test_every_check_ends_it_stopped_and_released(self):
        cases = {
            "guard_held": dict(guard_fails=True), "lodestar_started": dict(compose_fails=True), "gluetun_kept": dict(gluetun_replaced=True),
            "network_parent": dict(network_mode="bridge"), "lodestar_crawling": dict(crawling=[1, {"stopped": "STOP: x"}]),
            "watch": dict(watch=[1, {}]),
        }
        for name, knobs in list(cases.items()) + [("network_parent", dict(lodestar_pid=12))]:
            with self.subTest(name, **knobs):
                b = Bench().ready()
                b.set(**knobs)
                out = b.run("run.sh")
                self.assertIn("fail " + name, out, b.err)
                self.assertNotEqual(b.code, 0)
                self.assertEqual(out[-1], "ok guard_released")
                self.assertEqual("ok lodestar_stopped" in out, name != "guard_held")
                self.assertFalse(b.state()["boxes"].get("lodestar", {}).get("running", False))
                self.assertEqual(self.guard(b), [])
                self.assertEqual(b.has("report", "healthy"), name == "watch")  # the clock only for a crawl

    def test_it_refuses_before_the_guard(self):
        def used(b):
            os.utime(os.path.join(b.stack, "data", "lodestar.db"), (1, 1))
        for said, change in (("not_fired", lambda b: b.touch("report", "backstop-fired")), ("not_fired", lambda b: b.touch("report", "disk.log")),
                             ("not_fired", lambda b: os.remove(os.path.join(b.d, "paused"))),
                             ("updates_paused", lambda b: b.set(units={"apt-daily.timer": "active"})),
                             ("backstop_set", lambda b: b.set(units={"recovery-stop.timer": "inactive"})),
                             ("backstop_set", lambda b: b.set(units={"recovery-disk.timer": "inactive"})),
                             ("copy_sealed", used), ("copy_sealed", lambda b: b.touch("report", "healthy")),
                             ("copy_sealed", lambda b: os.remove(os.path.join(b.report, "seal.json")))):
            b = Bench().ready()
            change(b)
            self.assertEqual(b.run("run.sh"), ["fail " + said])
            self.assertEqual(self.guard(b), [])
        b = Bench().ready()
        self.assertEqual(b.run("run.sh", "sha256:" + "c" * 64), ["fail copy_sealed"])

    def test_a_gluetun_that_is_not_healthy_or_not_there_gets_no_lodestar(self):
        for said, change in (("gluetun_healthy", lambda boxes: boxes["gluetun"].update(health="unhealthy")),
                             ("gluetun_present", lambda boxes: boxes.pop("gluetun"))):
            b = Bench().ready()
            state = b.state()
            change(state["boxes"])
            b.write("state.json", state)
            self.assertEqual(b.run("run.sh"), ["ok copy_sealed", "ok guard_held", "fail " + said, "ok guard_released"], b.err)
            self.assertNotIn("lodestar", b.state()["boxes"])
            self.assertEqual(self.guard(b), [])

    def test_a_lodestar_that_only_a_kill_ends_is_down(self):
        b = Bench().ready()
        b.set(only_kill=True)
        self.assertEqual(b.run("run.sh")[-2:], ["ok lodestar_stopped", "ok guard_released"], b.err)
        self.assertFalse(b.state()["boxes"]["lodestar"]["running"])

    def test_the_guard_stays_while_lodestar_may_run(self):
        b = Bench().ready()
        b.set(never_stops=True)
        out = b.run("run.sh")
        self.assertEqual(out[-2:], ["fail lodestar_stopped", "fail guard_kept"], b.err)
        self.assertEqual(len(self.guard(b)), 2)
        self.assertFalse(b.state()["boxes"]["gluetun"]["running"])

    def test_a_signal_stops_lodestar_and_releases_the_guard(self):
        import signal
        b = Bench().ready()
        b.set(healthy=False)
        p = b.start("run.sh")
        for _ in range(3000):
            if any(c[:2] == ["docker", "compose"] for c in b.calls()):
                break
            time.sleep(0.01)
        p.send_signal(signal.SIGTERM)
        out = p.communicate(timeout=60)[0]
        self.assertEqual(p.returncode, 143)
        self.assertTrue(out.endswith("ok lodestar_stopped\nok guard_released\n"), out)
        self.assertEqual(self.guard(b), [])


class Prepared(unittest.TestCase):
    def store(self, schema=27, **settings):
        db = os.path.join(folder(), "lodestar.db")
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
        c.execute("BEGIN IMMEDIATE")
        with self.assertRaises((r.Stop, sqlite3.OperationalError)):  # something still has it open
            r.fold(db, connect=lambda *a, **kw: sqlite3.connect(*a, timeout=0, **kw))
        c.close()
        c = sqlite3.connect(db)
        c.execute("INSERT INTO torrents VALUES (2, 0, 0)")
        c.commit()
        self.assertEqual(r.fold(db), {"folded": True})
        self.assertEqual((r.counts(db)["torrents"], r.fold(db)), (2, {"folded": False}))
        c.close()
        link = os.path.join(folder(), "linked")
        os.symlink(os.path.dirname(db), link)
        with self.assertRaises(r.Stop):  # it could lead to data50m
            r.fold(os.path.join(link, "lodestar.db"))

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
        clean = {"rejudge_failed": 0, "rejudge_stalled": 0}
        self.assertEqual(self.settle([(run, 0, True), (done, None, True), (done, 9, True), (done, 0, True)]), {"settled_s": 240, **clean})
        self.assertEqual(self.settle([(done, 0, True), (done, 3, True), (done, 0, True)]), {"settled_s": 180, **clean})
        self.assertEqual(self.settle([({}, 0, True)], rejudge="no"), {"settled_s": 60, **clean})

    def test_a_re_judge_that_recovers_is_waited_for_and_counted(self):
        got = self.settle([({"started": 1, "failed": 2, "stalled": 1}, 0, True)] * 50 + [({"started": 1, "failed": 3, "stalled": 1, "done": 1}, 0, True)])
        self.assertEqual(got, {"settled_s": 3060, "rejudge_failed": 3, "rejudge_stalled": 1})

    def test_a_preparation_that_cannot_end_well_is_a_stop(self):
        run = {"started": 1}
        for looks, rejudge in (([(run, 0, True)], "yes"),                            # never done
                               ([({}, 0, True)], "yes"),                             # never started
                               ([({**run, "failed": 1}, 0, True)], "yes"),           # never recovers
                               ([(run, 0, True)], "no"),                             # not due
                               ([({}, 0, False)], "no")):
            with self.assertRaises(r.Stop, msg=(looks, rejudge)):
                self.settle(looks, rejudge, until=600)

    def test_an_answer_that_does_not_come_is_waited_for_a_while(self):
        good = dict(up=lambda: True, seen=lambda: dict(started=1, done=1, failed=0, stalled=0), lag=lambda: 0)
        for name in good:
            for wrong in (TimeoutError(), subprocess.TimeoutExpired("docker", 30), r.Unread("x"), ValueError(), KeyError("page_value")):
                for failing, ends in ((9, True), (10, False)):
                    left, now = [failing], [0.0]

                    def flaky():
                        left[0] -= 1
                        if left[0] >= 0:
                            raise wrong
                        return good[name]()
                    a = types.SimpleNamespace(until=1e9, rejudge="yes")
                    go = lambda: r.settle(a, clock=lambda: now[0], sleep=lambda s: now.__setitem__(0, now[0] + s), **{**good, name: flaky})
                    if ends:
                        self.assertEqual(go()["settled_s"], 600)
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
        d = folder()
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

    def run_it(self, pages, env=("TZ=Etc/UTC",), events=None, up=True, health=("healthy",), flaky=None):
        now = [0.0]

        def nth(xs):
            x = xs[min(int(now[0] // 30), len(xs) - 1)]
            if isinstance(x, Exception):
                raise x
            return x
        looks = dict(look=lambda: {"running": up, "health": nth(health)}, seen=lambda: events or {"started": 0},
                     env=lambda: list(env), get=lambda: nth(pages))
        if flaky:  # one look, the third, fails in this one of its parts
            name, wrong = flaky
            good = looks[name]
            looks[name] = lambda: good() if now[0] != 60 else (_ for _ in ()).throw(wrong)
        r.crawling(types.SimpleNamespace(until=600, container="lodestar", since=0), clock=lambda: now[0],
                   sleep=lambda s: now.__setitem__(0, now[0] + s), **looks)
        return now[0]

    def test_a_crawl_is_nodes_a_walk_and_rising_fetches(self):
        self.assertEqual(self.run_it([self.page(nodes=0, tcp=3), self.page(tcp=3), self.page(tcp=3), self.page(tcp=3, utp=1)]), 90)

    def test_it_waits_for_docker_to_call_it_healthy(self):
        rising = [self.page(tcp=n) for n in range(30)]
        self.assertEqual(self.run_it(rising, health=("starting",) * 4 + ("healthy",)), 120)
        with self.assertRaises(r.Stop):
            self.run_it(rising, health=("unhealthy",))

    def test_one_look_that_fails_is_taken_again(self):
        pages = [self.page(tcp=1)] * 3 + [self.page(tcp=n) for n in range(1, 30)]
        for name in ("look", "seen", "env", "get"):
            for wrong in (TimeoutError(), subprocess.TimeoutExpired("docker", 30), r.Unread("x"), ConnectionResetError(), ValueError()):
                self.assertEqual(self.run_it(pages, flaky=(name, wrong)), 120, (name, wrong))

    def test_what_does_not_crawl_is_a_stop(self):
        rising = [self.page(tcp=n) for n in range(30)]
        self.assertEqual(self.run_it(rising), 30)
        for kw in (dict(pages=[self.page()]),                                    # held or paused
                   dict(pages=[self.page(tcp=5)]),                               # nothing new
                   dict(pages=[self.page(nodes=0, tcp=n) for n in range(30)]),
                   dict(pages=[self.page(nodes=None, tcp=n) for n in range(30)]),
                   dict(pages=[self.page(max_id=0, tcp=n) for n in range(30)]),
                   dict(pages=[TimeoutError()])):
            with self.assertRaises(r.Stop, msg=kw) as e:
                self.run_it(**kw)
            self.assertEqual(str(e.exception), "STOP: nothing is being fetched")
        for kw, said in ((dict(events={"started": 1}), "re-judge"), (dict(up=False), "not running"),
                         (dict(env=["LODESTAR_DHT_ENABLED=false"]), "switched off"), (dict(env=["LODESTAR_SCRAPE_ENABLED=false"]), "switched off")):
            with self.assertRaises(r.Stop) as e:
                self.run_it(rising, **kw)
            self.assertIn(said, str(e.exception))


class Args(unittest.TestCase):
    def test_start_must_come_before_until(self):
        with self.assertRaises(SystemExit):
            r.args(["watch", "--until", "10", "--start", "20", "--out", "x", "--stack", "y"])

    def test_count_prints_a_fixed_stop_with_no_path(self):
        import contextlib
        import io
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = r.main(["count", os.path.join(folder(), "none.db")])
        self.assertEqual(rc, 1)
        self.assertEqual(json.loads(buf.getvalue()), {"stopped": "STOP: no store file"})


if __name__ == "__main__":
    unittest.main()
