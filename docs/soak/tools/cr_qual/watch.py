#!/usr/bin/env python3
"""The crawler qualification run's watch: stops the run at the first gap, or once its rate can't
pass any more, and says why.

  python3 -I watch.py run --entry ID --run DIR --out DIR --data DIR --collector-pid PID
  python3 -I watch.py env balanced|aggressive     Lodestar's settings, one VAR=value a line
  python3 -I watch.py qualified REPORT_DIR        what a passed run had in effect, for the candidate's
  python3 -I watch.py probe CONTAINER --data DIR  the dry run's check that it can read this machine
  python3 -I watch.py hours REPORT_DIR N          the rates of the first N closed hours, as `run` asks for them
  python3 -I watch.py early REPORT_DIR            the dry run's check that a slow run is stopped, and no other

`run` is started by qual.sh beside collect.py, as root on the test machine. It ends when the
collector does, or at the first thing that voids the run, and writes OUT/watch.json, whole and
then renamed, in the format verdict.py reads. It stops nothing itself: qual.sh does, from the
exit code (0: the collector finished its window; 1: anything else).

What it reads:
  every 2 s    wg0's byte counts in gluetun's network namespace. A crawl's worth of bytes
               going out with none coming back is a VPN pause, recorded from 10 s. The few bytes
               WireGuard and gluetun send by themselves never count, so a Lodestar that hangs isn't
               read as a pause.
  every 10 s   both containers and their Docker events, Docker itself, and the free space
  each sample  the collector's: a failed one is a gap. Lodestar is then asked for /healthz
               for up to 3 minutes, to tell a missed reading from a hang.
  each hour    of the 24 h window, once it's closed: verdict.py's own figures and rule (`early_stop`),
               in a process of its own, so the tunnel is looked at meanwhile. One line for the
               hour is printed. While anything is in doubt the run goes on.

Nothing it writes or prints carries an address, a path or a container's name.
"""

import argparse
from datetime import datetime, timezone
import http.client
import json
import math
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import verdict  # noqa: E402  (the stop codes and the pause rule, one copy)

collect = verdict.analyze_cr.collect

TICK, CHECK_EVERY = 2, 10
OVERLAP = 2                     # seconds each look at Docker's events reaches back over the last one
PROBE_CHECKS = 3                # full checks in the dry run
PAUSE_RECORDED = 10             # seconds of silence before it's a pause at all
SENDING = 1000                  # bytes sent in a tick that only a crawl sends
HUNG_AFTER, HANG_STOP = 120, 180  # no answer for this long is a hang; and then the run ends
GAP = verdict.analyze_cr.MAX_GAP
HOURS_WAIT = 300                # seconds the dry run gives one look at the closed hours
DOCKER_TRIES = 3                # unreadable checks in a row before the run ends
MIN_FREE = 10 * 2 ** 30
HEALTH = ("127.0.0.1", 8090)
FORMAT = ("{{.Id}}|{{.State.StartedAt}}|{{.State.Running}}|{{.RestartCount}}|"
          "{{if .State.Health}}{{.State.Health.Status}}{{end}}|{{.State.Pid}}")
FIXED = ("id", "started", "running", "restarts", "pid")  # none may change
EVENTS = ("health_status", "die", "kill", "oom", "stop", "restart", "start")


def stamp(seconds):
    return datetime.fromtimestamp(seconds, timezone.utc)


def iso(t):
    return t.isoformat().replace("+00:00", "Z")


def nanos(seconds):
    return round(seconds * 10 ** 9)


def docker_time(seconds):
    """A time as `docker events` takes it, whole seconds and nanoseconds."""
    return "%d.%09d" % divmod(nanos(seconds), 10 ** 9)


class Stop(Exception):
    """The run ends here, for one of verdict.STOPS."""


class Unreadable(Exception):
    """Docker or /proc couldn't be read this time."""


class System:
    """Everything the watch reads. The tests replace it."""

    def __init__(self, run_dir, data, collector_pid, proc="/proc", docker_pid="/run/docker.pid"):
        self.run_dir, self.data, self.collector_pid = Path(run_dir), data, collector_pid
        self.proc, self.docker_pid = Path(proc), Path(docker_pid)
        self.offset, self.last, self.looking = 0, None, None

    def now(self):
        """The time of day, for what's written down and for Docker's events."""
        return time.time()

    def clock(self):
        """For every span: a corrected time of day never makes one longer or shorter."""
        return time.monotonic()

    def sleep(self, seconds):
        time.sleep(seconds)

    def docker(self, argv):
        try:
            done = subprocess.run(["docker", *argv], capture_output=True, text=True, timeout=20, check=False)
        except (OSError, subprocess.SubprocessError):
            raise Unreadable from None
        if done.returncode != 0:
            raise Unreadable
        return done.stdout

    def container(self, name):
        """(id, started, running, restarts, health, pid)."""
        parts = self.docker(["inspect", "--type", "container", "-f", FORMAT, name]).strip().split("|")
        if len(parts) != 6:
            raise Unreadable
        return {"id": parts[0], "started": parts[1], "running": parts[2] == "true", "restarts": parts[3],
                "health": parts[4], "pid": parts[5]}

    def events(self, ids, since, until):
        """(container id, action, nanoseconds since 1970) for each event in the span, both ends included."""
        argv = ["events", "--since", docker_time(since), "--until", docker_time(until),
                "--format", "{{.Actor.ID}} {{.TimeNano}} {{.Action}}"]
        argv += [x for i in ids for x in ("--filter", "container=" + i)] + [x for e in EVENTS for x in ("--filter", "event=" + e)]
        out = []
        for line in self.docker(argv).splitlines():
            parts = line.split(None, 2)
            if not parts:
                continue
            if len(parts) != 3 or not parts[1].isdecimal():
                raise Unreadable  # an event nobody could place is never taken for none
            out.append((parts[0], parts[2], int(parts[1])))
        return out

    def docker_identity(self):
        try:
            return self.docker_pid.read_text().strip()
        except OSError:
            return None

    def tunnel(self, pid):
        """wg0's (received, sent) bytes, or None when the interface is gone."""
        try:
            text = (self.proc / str(int(pid)) / "net" / "dev").read_text()
        except (OSError, ValueError):
            raise Unreadable from None
        for line in text.splitlines():
            name, sep, rest = line.partition(":")
            fields = rest.split()
            if sep and name.strip() == "wg0" and len(fields) >= 9:
                return int(fields[0]), int(fields[8])
        return None

    def free(self):
        s = os.statvfs(self.data)
        return s.f_bavail * s.f_frsize

    def rows(self):
        """The collector's samples since the last call; a line still being written waits."""
        try:
            with (self.run_dir / "samples.jsonl").open("rb") as f:
                f.seek(self.offset)
                data = f.read()
        except OSError:
            return []
        whole = data[:data.rfind(b"\n") + 1]
        self.offset += len(whole)
        out = []
        for line in whole.splitlines():
            try:
                row = json.loads(line)
            except ValueError:
                row = None
            out.append(row if isinstance(row, dict) else {})
        return out

    def answers(self):
        """Whether Lodestar says it's healthy."""
        conn = http.client.HTTPConnection(*HEALTH, timeout=3)
        try:
            conn.request("GET", "/healthz")
            return conn.getresponse().status == 200
        except (OSError, http.client.HTTPException):
            return False
        finally:
            conn.close()

    def collector_running(self):
        """The collector's process; one that ended but isn't reaped yet has ended."""
        try:
            stat = (self.proc / str(self.collector_pid) / "stat").read_text()
        except OSError:
            return False
        return stat.rpartition(")")[2].split()[:1] != ["Z"]

    def uplink(self):
        run = verdict.read_json(self.run_dir / "run.json") or {}
        network = run.get("network_identity")
        return network.get("uplink_hash") if isinstance(network, dict) else None

    def result(self):
        return verdict.read_json(self.run_dir / "result.json")

    def look_at_hours(self, hours):
        """Starts verdict.py's look at the first `hours` closed hours. One that still runs is
        dropped: the new one covers its hours too."""
        self.drop_look()
        self.looking = subprocess.Popen([sys.executable, "-I", str(Path(__file__).resolve()), "hours", str(self.run_dir.parent),
                                         str(hours)], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True)

    def hours_seen(self):
        """What the look found, once; None while it runs, and {} when it failed."""
        if self.looking is None or self.looking.poll() is None:
            return None
        done, self.looking = self.looking, None
        try:
            found = json.loads(done.communicate()[0])
        except ValueError:
            return {}
        return found if done.returncode == 0 and isinstance(found, dict) else {}

    def drop_look(self):
        if self.looking is not None:
            self.looking.kill()
            self.looking.communicate()
            self.looking = None


class Watch:
    def __init__(self, system, entry):
        self.sys, self.entry, self.since, self.zero = system, entry, system.now(), system.clock()
        self.stopped_by = None      # set by a signal
        self.pauses = []
        self.sent_at = None
        self.own = set()  # every address the machine is known to have had, hashed
        self.silent_since = self.traffic = self.last_tick = None
        self.good_row = self.last_row = self.failing_since = self.exit = None
        self.unreadable = 0
        self.hung = False
        self.vpn_ok = self.host_ok = None
        self.saw = None  # what the last look at a container showed, for the log
        self.closed = self.asked = self.said = 0  # hours: closed, looked at, and printed
        self.judged_on = None  # the closed hours a stop for the rate rests on

    def at(self, clock):
        """The time of day of a moment on the monotonic clock."""
        return stamp(self.since + clock - self.zero)

    # -- the VPN
    def check_tunnel(self):
        now = self.sys.clock()  # when the counters are read, not when a round with slow calls began
        if self.last_tick is not None and now - self.last_tick > verdict.PAUSE_MAX_SECONDS:
            raise Stop("watch_error")  # a silence as long as the limit could have gone unseen
        seen = self.sys.tunnel(self.gluetun["pid"])
        if seen is None or self.traffic and (seen[0] < self.traffic[0] or seen[1] < self.traffic[1]):
            raise Stop("vpn_interface_replaced")  # gluetun rebuilds wg0 when it reconnects
        if self.traffic is not None:
            crawling = seen[1] - self.traffic[1] >= SENDING
            if seen[0] > self.traffic[0]:
                # Until now if it was still sending; else until it last did, since nothing was missing after.
                self.end_pause(now if self.sent_at == self.last_tick else self.sent_at)
            elif crawling:  # sending that stops and starts again stays one pause: nothing came back
                self.silent_since = self.last_tick if self.silent_since is None else self.silent_since
                self.sent_at = now
        self.traffic, self.last_tick = seen, now
        if self.silent_since is not None and self.sent_at - self.silent_since > verdict.PAUSE_MAX_SECONDS:
            raise Stop("vpn_silent")

    def end_pause(self, now):
        since, self.silent_since = self.silent_since, None
        if since is not None and now - since >= PAUSE_RECORDED:
            self.pauses.append((self.at(since), round(now - since, 1)))
            stop = verdict.pause_stop(sorted(self.pauses))
            if stop:
                raise Stop(stop)

    def pausing(self):
        return self.silent_since is not None and self.sent_at - self.silent_since >= PAUSE_RECORDED

    # -- the containers and the machine: the VPN and the machine are read before Lodestar, so
    # what caused a crash is what gets recorded
    def check_machine(self, now):
        if self.sys.docker_identity() != self.docker:
            self.host_ok = False
            raise Stop("docker_restarted")
        if self.sys.free() < MIN_FREE:
            self.host_ok = False
            raise Stop("disk_low")
        self.host_ok = True

    def look(self):
        """Docker's events since the watch began that no whole check has judged yet. Each look reaches
        back over the last: Docker may still have been writing one down. What a check that broke off
        had fetched comes again in the next. The time gone by is read on the monotonic clock too, so
        a time of day set back hides nothing that happened after it."""
        self.looked, self.looked_clock = self.sys.now(), self.sys.clock()
        since = min(self.checked, self.looked - (self.looked_clock - self.checked_clock)) - OVERLAP
        self.fetched = self.sys.events([self.gluetun["id"], self.lodestar["id"]], since, self.looked)
        self.events = [e for e in self.fetched if e[2] >= nanos(self.began) and e not in self.judged]

    def acts(self, box):
        return {action.split(":")[0] for i, action, _ in self.events if i == box["id"]}

    def note(self, before, box, skip=()):
        """For the log, in fixed words only: no id, address or path."""
        changed = [k for k in FIXED if box[k] != before[k]]
        if before is self.gluetun and box["health"] != "healthy":
            changed.append("health")
        self.saw = changed, [(a if a in EVENTS else "other", round((at - nanos(self.began)) / 10 ** 6))
                             for i, action, at in self.events for a in [action.split(":")[0]] if i == before["id"] and a not in skip]

    def told(self, stop):
        """What made it stop at a container: the fields that differ, and the events that count,
        each with its milliseconds since the watch began. None for any other stop."""
        if stop not in ("lodestar_restarted", "lodestar_exited", "gluetun_restarted", "gluetun_unhealthy"):
            return None
        if self.saw is None:
            return f"saw {stop}: the collector's end"
        fields, events = self.saw
        return (f"saw {stop}: changed {' '.join(fields) or 'none'}; "
                f"events {' '.join(f'{a}+{ms}ms' for a, ms in events) or 'none'}")

    def check_gluetun(self, now):
        gluetun = self.sys.container("gluetun")
        self.look()
        self.note(self.gluetun, gluetun)
        own = self.acts(self.gluetun)
        if any(gluetun[k] != self.gluetun[k] for k in FIXED) or own - {"health_status"}:
            raise Stop("gluetun_restarted")
        if gluetun["health"] != "healthy" or own:
            raise Stop("gluetun_unhealthy")

    def check_lodestar(self, now):
        self.vpn_ok = True
        lodestar = self.sys.container("lodestar")
        self.note(self.lodestar, lodestar, skip={"health_status"})
        acts = self.acts(self.lodestar) - {"health_status"}
        if not lodestar["running"]:
            raise Stop("lodestar_exited")
        if any(lodestar[k] != self.lodestar[k] for k in FIXED) or acts:
            raise Stop("lodestar_restarted")
        self.judged, self.checked, self.checked_clock = set(self.fetched), self.looked, self.looked_clock

    # -- the collector
    def check_samples(self, now):
        for row in self.sys.rows():
            self.last_row = now
            good = row.get("metrics_ok") is True and row.get("health") == 200
            egress = row.get("egress")
            if isinstance(egress, dict) and egress.get("read") == "ok":
                if self.exit not in (None, egress.get("hash")):
                    raise Stop("exit_changed")
                self.exit = egress.get("hash")
            own = row.get("uplink")
            if isinstance(own, dict) and own.get("read") == "ok":
                self.own.add(own.get("hash"))
            if self.exit is not None:
                if self.exit in self.own | {self.sys.uplink()}:  # the launch's address too
                    raise Stop("exit_changed")  # the machine's own connection; the verdict says so
            marks = row.get("boundary")  # the hour marks this reading passed; mark k closes hour k
            self.closed = max([self.closed, *(k for k in marks if type(k) is int)] if isinstance(marks, list) else [self.closed])
            self.good_row = self.good_row or good
            if self.good_row and not good and self.failing_since is None:
                self.failing_since = now
        if self.failing_since is not None:
            if self.sys.answers():
                raise Stop("scrape_failed")
            silent = now - self.failing_since
            self.hung = silent >= HUNG_AFTER
            if silent >= HANG_STOP:
                raise Stop("lodestar_hung")
        elif now - self.last_row > GAP:
            raise Stop("scrape_gap")

    # -- the rate
    def check_rate(self):
        """Ends the run once the closed hours of the 24 h window show that its rate can't pass. A
        look that failed, or evidence with anything wrong in it, decides nothing."""
        due = min(self.closed, verdict.WINDOW_HOURS)  # the hours after the window have no rate line
        if due > self.asked:
            self.asked = due
            self.sys.look_at_hours(due)
        if self.failing_since is not None or self.unreadable or self.silent_since is not None:
            return  # what's found waits until that is settled
        found = self.sys.hours_seen()
        if found is None:
            return
        for text in hour_lines(found, self.asked, self.said):
            print(text, flush=True)
        self.said = max(self.said, len(found.get("rates") or []))
        if found.get("stop") in verdict.EARLY_STOPS and found.get("unsure") == []:
            self.judged_on = found["hours"]
            raise Stop(found["stop"])

    def look_at_rate(self):
        """`check_rate`, whose own faults never end a run: only the rate it found does."""
        try:
            self.check_rate()
        except Stop:
            raise
        except Exception as error:  # noqa: BLE001: a good run isn't worth less for it
            print(f"look at the hours failed ({type(error).__name__})", file=sys.stderr)

    def collector_end(self):
        """The stop code for a collector that ended; None for a finished window, and for an end
        that is Lodestar's own failure with no code here (the collector's reason names it)."""
        self.saw = None
        reason = str((self.sys.result() or {}).get("reason") or "")
        if not reason:
            return "collector_lost"
        if reason.startswith("process_exited") and reason not in verdict.COLLECTOR_FAILURES:
            return "lodestar_exited"
        if reason in verdict.COLLECTOR_FAILURES:
            what = verdict.COLLECTOR_FAILURES[reason]
            return what if what in verdict.LODESTAR_STOPS else None
        return {"baseline_window_complete": None, "disk_reserve_reached": "disk_low",
                "operator_stop": "stopped_by_hand"}.get(reason, "collector_lost")

    # -- the loop
    def start(self):
        now = self.sys.clock()
        self.docker = self.sys.docker_identity()
        # Before the containers are read: what happens to one from here on is seen in one or the
        # other. Their own start is older, and is no act.
        self.began = self.checked = self.sys.now()
        self.checked_clock = self.sys.clock()
        self.judged, self.events = set(), []
        self.gluetun, self.lodestar = self.sys.container("gluetun"), self.sys.container("lodestar")
        self.last_row = now
        if self.docker is None:
            raise Stop("watch_error")
        self.note(self.gluetun, self.gluetun)
        if not self.gluetun["running"] or self.gluetun["health"] != "healthy":
            raise Stop("gluetun_unhealthy")
        self.check_tunnel()

    def tick(self, full):
        now = self.sys.clock()
        try:
            if full:
                self.check_machine(now)
                self.check_gluetun(now)
            self.check_tunnel()
            if full:
                self.check_lodestar(now)
            self.unreadable = 0 if full else self.unreadable
        except Unreadable:
            # gluetun's process gone, or Docker not answering: look at once, then a few more times
            self.unreadable += 1
            self.vpn_ok = None
            if self.sys.docker_identity() != self.docker:
                self.host_ok = False
                raise Stop("docker_restarted") from None
            if self.unreadable >= DOCKER_TRIES:
                raise Stop("watch_error") from None
            return
        self.check_samples(now)

    def loop(self):
        """The stop code, or None when the collector finished its window."""
        next_full = self.sys.clock()
        try:
            self.start()
            while True:
                if self.stopped_by:
                    return self.stopped_by
                ended = not self.sys.collector_running()  # read first, so its last rows are in
                now = self.sys.clock()
                full = ended or self.unreadable > 0 or now >= next_full
                if full:
                    next_full = now + CHECK_EVERY
                self.tick(full)
                if ended and self.unreadable == 0:  # else a few more tries, up to watch_error
                    return self.collector_end()
                if not ended:
                    self.look_at_rate()
                self.sys.sleep(TICK)
        except Stop as stop:
            return str(stop)
        except Exception:  # noqa: BLE001: a watch that can't watch ends the run too
            return "watch_error"

    def record(self, stop):
        now = self.sys.now()
        if stop in verdict.CAUSE_STOPS:
            on_host = stop in ("host_rebooted", "docker_restarted", "disk_low")
            self.vpn_ok, self.host_ok = (self.vpn_ok if on_host else False), (False if on_host else self.host_ok)
        elif stop is not None and self.pausing():  # within the limit, it's only a pause
            self.vpn_ok = False
        pauses = list(self.pauses)
        if self.pausing():
            pauses.append((self.at(self.silent_since), round(self.sent_at - self.silent_since, 1)))
        early = {"hours": self.judged_on} if stop in verdict.EARLY_STOPS else {}
        return {**early, "schema": 1, "entry_id": self.entry, "watched_from": iso(stamp(self.since)), "watched_to": iso(stamp(now)), "stop": stop, "vpn_ok": self.vpn_ok, "host_ok": self.host_ok,
                "hung_before_stop": self.hung if stop is not None else False,
                "pauses": [{"utc": iso(t), "seconds": s} for t, s in pauses]}


def hour_lines(found, asked, said):
    """For the log, one line for each closed hour not printed yet: numbers and the analyzer's own
    check names only."""
    rates, unsure = found.get("rates") or [], [n for n in found.get("unsure") or [] if n in verdict.known_checks()]
    out = [f"hour {k}: {verdict.shown(rate, False)} a minute" for k, rate in enumerate(rates, 1) if k > said]
    if out:
        out[-1] += f", mean so far {verdict.shown(found.get('mean'), False)}"
    elif not rates:
        out = [f"hour {asked}: not read"]
    if out and unsure:
        out[-1] += ", not judged: " + " ".join(unsure)
    return out


def write_whole(path, doc):
    part = path.with_name(path.name + ".part")
    with part.open("w", encoding="utf-8") as f:
        f.write(json.dumps(doc, sort_keys=True) + "\n")
        f.flush()
        os.fsync(f.fileno())
    os.replace(part, path)


def settings(preset):
    """Every crawler setting of the run, each explicit, from verdict.py's one copy."""
    out = {collect.SWITCH_ENV[name]: on for name, on in {**verdict.SWITCHES, "safe_restart": True}.items()}
    lines = [f"{var}={'true' if on else 'false'}" for var, on in sorted(out.items())]
    return lines + ([] if preset == "balanced" else [f"LODESTAR_INTENSITY={preset}"])


class OneBox:
    """For the dry run: the real machine, with its one container in the place of both. The tunnel
    is made up, as there's none before the VPN login."""

    def __init__(self, system, container):
        self.sys, self.name = system, container
        for reader in ("now", "clock", "sleep", "docker_identity", "free"):
            setattr(self, reader, getattr(system, reader))

    def container(self, name):
        box = self.sys.container(self.name)
        return {**box, "id": "vpn " + box["id"], "health": "healthy"} if name == "gluetun" else box

    def events(self, ids, since, until):
        seen = self.sys.events(ids[1:], since, until)  # ids[1] is the container's own
        return seen + [("vpn " + i, action, at) for i, action, at in seen if not action.startswith("health_status")]

    def tunnel(self, _pid):
        return 0, 0

    def rows(self):
        return []


def probe_watch(system, container):
    """The run's own checks, begun now: why they stopped or couldn't read, or None."""
    watch = Watch(OneBox(system, container), "probe")
    try:
        watch.start()
        for _ in range(PROBE_CHECKS):
            system.sleep(TICK)
            watch.tick(True)
            if watch.unreadable:
                return "unreadable"
    except Stop as stop:
        if watch.told(str(stop)):
            print(watch.told(str(stop)))
        return str(stop)
    except Exception:  # noqa: BLE001: whatever went wrong, the watch wouldn't work here
        return "error"
    return None


def probe(system, container, since):
    """The dry run's check on the real machine, straight after the container's start: the watch's
    own checks, then every reader. The failed ones by name."""
    stopped = probe_watch(system, container)
    failed = ["checks_" + stopped] if stopped else []

    def ok(name, read):
        try:
            good = read()
        except Exception:  # noqa: BLE001: whatever went wrong, this reader doesn't work here
            good = False
        if not good:
            failed.append(name)
    seen = {}
    ok("docker_identity", system.docker_identity)
    ok("container", lambda: seen.update(system.container(container)) or seen["running"] and int(seen["pid"]) > 0)

    def own_start():
        """Seen by the reader, up to its own nanosecond, and not from the next one on."""
        def starts(a, b):
            return [t for _, action, t in system.events([seen["id"]], a, b) if action == "start"]
        now = system.now()
        at, = starts(since, now)
        # A float holds a time of day to about a quarter of a microsecond.
        return starts(at / 10 ** 9 - 1e-6, now) == [at] and starts(at / 10 ** 9 + 1e-6, now) == []
    ok("events", own_start)
    ok("network", lambda: system.tunnel(seen["pid"]) is None)  # read, and rightly without a wg0
    ok("free", lambda: system.free() > 0)
    return failed


# -- the dry run's check on the early stop
def made_up(source, folder, rates):
    """A run that never was, in the real run's format: the rehearsal's own last reading once a
    minute, an hour of warm-up and then one hour for each of `rates`, with the counters of new
    torrents raised to give it. So a reading these tools can't take shows here, not in hour 6."""
    source, folder = Path(source), Path(folder)
    (folder / "run/metrics").mkdir(parents=True)
    run = verdict.read_json(source / "run/run.json")
    run["settings"] = {**{k: v for k, v in run["settings"].items() if k not in ("hour_seconds", "tail_hours")},
                       "rehearsal": False, "baseline_hours": verdict.WINDOW_HOURS, "warmup_minutes": 60}
    (folder / "run/run.json").write_text(json.dumps(run), encoding="utf-8")
    (folder / "qual.json").write_bytes((source / "qual.json").read_bytes())
    rows = [r for r in verdict.analyze_cr.load_rows(source / "run", "comb") if r["ok"]]
    last, mark = rows[-1], next(r["row"] for r in rows if r["row"].get("boundary"))
    plain = {k: v for k, v in last["row"].items() if k not in {"boundary", "public_ip", "uplink", "egress", "api"}}
    moving = {("searchable_new_total", (("origin", "network"),)), ("discovery_to_searchable_seconds_count", ()),
              *(("discovery_to_searchable_seconds_bucket", (("le", e),)) for e in collect.LATENCY_EDGES)}
    fixed = {(n, k): v for n, series in last["snap"].items() for k, v in series.items() if (n, k) not in moving}
    began = last["values"]["start_time_seconds"]
    with (folder / "run/samples.jsonl").open("w", encoding="utf-8") as f:
        for i in range(60 * (len(rates) + 1) + 2):
            now, crawled = began + 5 + 60 * i, max(0, i - 60)  # minutes since the warm-up
            found = math.floor(sum(r * min(60, max(0, crawled - 60 * k)) for k, r in enumerate(rates)))
            row = {**plain, "sequence": i, "elapsed_seconds": 5.0 + 60 * i, "time": iso(stamp(now))}
            if i == 0:
                row.update({k: rows[0]["row"][k] for k in ("public_ip", "uplink", "egress") if k in rows[0]["row"]})
            elif i >= 60 and i % 60 == 0:
                row.update({k: mark[k] for k in ("public_ip", "uplink", "egress", "api") if k in mark}, boundary=[i // 60 - 1])
                if isinstance((row.get("api") or {}).get("imports"), dict):
                    row["api"] = {**row["api"], "imports": {**row["api"]["imports"], "to_unix": now + 60}}
            f.write(json.dumps(row) + "\n")
            text = ("lodestar_%s%s %.3f\n" % (n, "{%s}" % ",".join(f'{a}="{b}"' for a, b in k) if k else "", v)
                    for (n, k), v in [*fixed.items(), *((m, found) for m in moving)])
            (folder / f"run/metrics/{i:05d}.prom").write_text("".join(text), encoding="utf-8")


# The hours' rates, and what the watch has to find as each of them closes.
MADE_UP = (([82.0] * verdict.MEAN_FROM_HOUR, [None] * (verdict.MEAN_FROM_HOUR - 1) + ["rate_mean_lost"]),
           ([110.0, 110.0, 66.0], [None, None, "rate_hour_low"]),
           ([75.0] + [110.0] * verdict.MEAN_FROM_HOUR, [None] * (verdict.MEAN_FROM_HOUR + 1)))


def early_check(report):
    """The dry run's check on the early stop: the watch's own look, at made-up hours, and the
    verdict on a run that ends there. The failed parts by name. With nobody to reach, no switch
    shows an effect, so only readings that are missing or unusable count here, and none that the
    rehearsal's own verdict already named."""
    expected = set((verdict.read_json(Path(report) / "verdict/verdict.json") or {}).get("failed_checks") or [])
    failed, unread = set(), set()
    for rates, want in MADE_UP:
        with tempfile.TemporaryDirectory() as folder:
            made_up(report, folder, rates)
            system = System(Path(folder) / "run", folder, 0)
            for hours, stop in enumerate(want, 1):
                system.look_at_hours(hours)
                until = system.clock() + HOURS_WAIT
                while (found := system.hours_seen()) is None and system.clock() < until:
                    system.sleep(0.1)
                system.drop_look()
                found = found or {}
                read = found.get("rates") or []
                if len(read) != hours or any(abs(a - b) > 3 for a, b in zip(read, rates)):
                    failed.add("hours_read")
                elif found["stop"] != stop:
                    failed.add("hours_judged")
                elif stop:
                    watch = Watch(system, verdict.read_json(Path(folder) / "qual.json")["entry_id"])
                    watch.judged_on = hours
                    write_whole(Path(folder) / "watch.json", watch.record(stop))
                    told = verdict.judge_folder(folder)
                    if verdict.early_words(hours, stop) not in told["headline"] or verdict.problems(told):
                        failed.add("verdict")
                unread |= {n for n in found.get("unread") or [] if n not in expected and n in verdict.known_checks()}
    if unread:
        failed.add("hours_whole")
        print(f"saw hours_unread: {' '.join(sorted(unread))}")
    return sorted(failed)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    r = sub.add_parser("run")
    r.add_argument("--entry", required=True)
    r.add_argument("--run", required=True)
    r.add_argument("--out", required=True, type=Path)
    r.add_argument("--data", required=True)
    r.add_argument("--collector-pid", required=True, type=int)
    e = sub.add_parser("env")
    e.add_argument("preset", choices=sorted(verdict.ARM))
    q = sub.add_parser("qualified")
    q.add_argument("report", type=Path)
    b = sub.add_parser("probe")
    b.add_argument("container")
    b.add_argument("--data", required=True)
    b.add_argument("--since", required=True, type=int, help="before the container started, in seconds since 1970")
    h = sub.add_parser("hours")
    h.add_argument("report", type=Path)
    h.add_argument("hours", type=int)
    c = sub.add_parser("early")
    c.add_argument("report", type=Path)
    args = parser.parse_args(argv)
    if args.command == "hours":
        os.nice(19)  # beside a crawl that is being measured
        print(json.dumps(verdict.so_far(args.report, args.hours)))
        return 0
    if args.command == "early":
        failed = early_check(args.report)
        print("\n".join(f"fail early_{f}" for f in failed) or "ok early_stop")
        return 1 if failed else 0
    if args.command == "probe":
        failed = probe(System(args.data, args.data, 0), args.container, args.since)
        print("\n".join(f"fail watch_{f}" for f in failed) or "ok watch_probe")
        return 1 if failed else 0
    if args.command == "qualified":
        found = verdict.qualified(args.report)
        if found is None:
            return 1
        print(json.dumps(found, sort_keys=True, separators=(",", ":")))
        return 0
    if args.command == "env":
        print("\n".join(settings(args.preset)))
        return 0
    system = System(args.run, args.data, args.collector_pid)
    watch = Watch(system, args.entry)

    def on_signal(_number, _frame):
        # The backstop leaves its mark before it stops the unit.
        watch.stopped_by = "backstop" if (args.out / "backstop-fired").exists() else "stopped_by_hand"
    for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(number, on_signal)
    stop = watch.loop()
    system.drop_look()
    write_whole(args.out / "watch.json", watch.record(stop))
    if watch.told(stop):
        print(watch.told(stop))
    print("ok watch" if stop is None else f"fail watch {stop}")
    return 0 if stop is None else 1


if __name__ == "__main__":
    sys.exit(main())
