"""The round-1 tunnel watcher (vm/tunnel-watch.py, X-cr-round1-tunnel). No network.

Two layers:
- **Simulated:** a virtual clock, a model of gluetun v3.41.3 (it rebuilds wg0 every ~6 s while
  its health check fails, and swaps its peer on an authorised PUT) and a model of a PIA server
  that forgets keys. Covers the triggers, every restore path, the gaps recorded, and the
  hourly summaries, without waiting.
- **Real parts:** the PIA client against a local TLS server signed by a test CA, the host
  commands through stub `nsenter`, `docker`, `ip` and `wg`, the control-server child against
  a local HTTP server, and one real-time restore end to end with the shipped thresholds.

Every output is checked for addresses, keys, the token and the password.
"""

import base64
import contextlib
import hashlib
import importlib.util
import io
import json
import os
import re
import shutil
import signal
import socket
import ssl
import stat
import subprocess
import sys
import tempfile
import threading
import time
import types
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parents[1]
SCRIPT = HERE / "vm" / "tunnel-watch.py"
_spec = importlib.util.spec_from_file_location("tunnel_watch", SCRIPT)
tw = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(tw)

# cmd_watch installs handlers for SIGTERM, SIGINT and SIGHUP (ignored). An ignored signal stays
# ignored in every child process, and bash can't trap a signal ignored at entry, so a leaked
# SIG_IGN broke test_vm_step's hangup test. Every class that calls cmd_watch restores them.
SIGNALS = (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)
SIGNALS_AT_IMPORT = {sig: signal.getsignal(sig) for sig in SIGNALS}


def tearDownModule():
    for sig, handler in SIGNALS_AT_IMPORT.items():
        signal.signal(sig, handler)


class RestoresSignals(unittest.TestCase):
    def setUp(self):
        saved = {sig: signal.getsignal(sig) for sig in SIGNALS}
        self.addCleanup(lambda: [signal.signal(k, v) for k, v in saved.items()])


ENDPOINT = "192.0.2.10"  # documentation addresses only
PEER_IP, PEER_IP2 = "10.1.2.3", "10.9.8.7"
USER, PASSWORD, TOKEN, TOKEN2 = "p1234567", "pw-SECRET-value", "TOKEN-SECRET-value-1", "TOKEN-SECRET-value-2"
CN = "catest401"
T0 = 1_796_000_000.0  # 2026-11-30T00:53:20Z, 3,200 s past a whole hour


def key_of(seed):
    return base64.b64encode(hashlib.sha256(seed.encode()).digest()).decode()


def pub_of(priv):  # the stubs' and models' stand-in for X25519
    return key_of("pub:" + priv)


PRIV, SERVER_KEY, SERVER_KEY2 = key_of("priv"), key_of("server"), key_of("server2")


def conf_text(priv=PRIV, peer_ip=PEER_IP, server_key=SERVER_KEY, port=1337):
    return tw.CONF.format(priv=priv, peer_ip=peer_ip, server_key=server_key, ip=ENDPOINT, port=port)


def stack_dir(test):
    d = Path(tempfile.mkdtemp())
    test.addCleanup(shutil.rmtree, d, True)
    (d / "secrets").mkdir(mode=0o700)
    (d / "secrets" / "wg0.conf").write_text(conf_text())
    os.chmod(d / "secrets" / "wg0.conf", 0o600)
    (d / "secrets" / "gluetun-auth.toml").write_text(tw.auth_toml("k" * 43))
    os.chmod(d / "secrets" / "gluetun-auth.toml", 0o600)
    login = d / "login.json"
    login.write_text(json.dumps({"username": USER, "password": PASSWORD}))
    os.chmod(login, 0o600)
    return d


def assert_clean(test, text, extra=()):
    """No address, key, token or password in an output."""
    for secret in (ENDPOINT, PEER_IP, PEER_IP2, PRIV, SERVER_KEY, SERVER_KEY2, TOKEN, TOKEN2, USER, PASSWORD,
                   "k" * 43, *extra):
        test.assertNotIn(secret, text)
    test.assertNotRegex(text, r"(?<![0-9])(?:[0-9]{1,3}\.){3}[0-9]{1,3}(?![0-9])")
    test.assertNotRegex(text, r"[A-Za-z0-9+/]{43}=")


# ------------------------------------------------------------------ the simulation
class Server:
    """A PIA WireGuard server: which public keys it accepts, and what it answered each."""

    def __init__(self):
        self.keys = {pub_of(PRIV): {"server_key": SERVER_KEY, "port": 1337, "peer_ip": PEER_IP}}
        self.mode = "ok"  # ok | refuse_current | down | moved
        self.blackhole = False  # takes registrations, but no traffic ever comes back
        self.reply_changes = {}  # fields that differ in the next registration's answer
        self.tokens = {TOKEN}
        self.calls = []


class FakePIA:
    def __init__(self, server, clock):
        self.server, self.clock = server, clock
        self.token_calls = 0
        self.token_values = [TOKEN]
        self.list_calls = []  # when the server list was fetched (virtual time)

    def token(self, user, password):
        self.token_calls += 1
        if (user, password) != (USER, PASSWORD):
            return None
        return self.token_values[min(self.token_calls, len(self.token_values)) - 1]

    def server_name(self, ip):
        self.list_calls.append(self.clock.t)
        return CN if ip == ENDPOINT else None

    def addkey(self, ip, cn, token, pubkey):
        s = self.server
        s.calls.append((self.clock.t, pubkey))
        self.clock.t += 1.5  # PIA's answer takes a moment
        if ip != ENDPOINT:
            return tw.Reply(False, code="no_reply")
        if cn != CN:  # PIA's certificate doesn't carry that name: the token never goes out
            return tw.Reply(False, code="certificate_name")
        if s.mode == "down":
            return tw.Reply(False, code="no_reply")
        if token not in s.tokens:
            return tw.Reply(False, http=200, pia_status="ERROR", auth_refused=True, code="refused")
        if s.mode == "refuse_current" and pubkey == pub_of(PRIV):
            return tw.Reply(False, http=200, pia_status="ERROR", code="refused")
        f = {"server_key": SERVER_KEY, "port": 1337, "peer_ip": PEER_IP, **s.reply_changes}
        if s.mode == "moved":  # another server answered: this one still doesn't know the key
            return tw.Reply(True, http=200, pia_status="OK", fields={**f, "server_ip": "198.51.100.7"})
        s.keys[pubkey] = dict(f)
        server_ip = ENDPOINT
        return tw.Reply(True, http=200, pia_status="OK", fields={**f, "server_ip": server_ip})


class Clock:
    def __init__(self):
        self.t = T0


class Gluetun:
    """gluetun v3.41.3 as round 1 runs it: its in-memory peer, wg0's counters, the restart
    loop while its health check fails, and the control server's PUT."""

    def __init__(self, clock, server):
        self.clock, self.server = clock, server
        self.peer = {"priv": PRIV, "server_key": SERVER_KEY, "port": 1337, "peer_ip": PEER_IP}
        self.ifindex, self.rx, self.tx, self.hs = 5, 1000, 1000, int(T0) - 30
        self.sending = True
        self.rekey = True  # False: no new handshake while traffic flows (a late or lost rekey)
        self.down_since = None
        self.next_rebuild = None
        self.puts = []
        self.running, self.paused, self.pid = True, False, 4242

    def peer_ok(self):
        if self.server.blackhole:
            return False
        k = self.server.keys.get(pub_of(self.peer["priv"]))
        return k is not None and all(self.peer[f] == k[f] for f in ("server_key", "port", "peer_ip"))

    def rebuild(self):
        self.ifindex += 1
        self.rx = self.tx = 0
        self.hs = 0

    def advance(self, dt):
        """Move the model on by dt seconds, in 1 s steps."""
        end = self.clock.t + dt
        while self.clock.t < end:
            step = min(1.0, end - self.clock.t)
            self.clock.t += step
            now = self.clock.t
            if not self.running:
                continue
            if self.peer_ok():
                # A rekey, the first handshake on a new wg0, or WireGuard's own retry (every 5 s)
                # reaching a server that knows the key again.
                if self.hs == 0 or (self.rekey and now - self.hs >= 120) or self.down_since is not None:
                    self.hs = int(now)
                self.down_since = self.next_rebuild = None
                if self.sending:
                    self.rx += int(500 * step)
                    self.tx += int(500 * step)
            else:
                if self.down_since is None:
                    self.down_since = now
                    self.next_rebuild = now + 60  # its periodic health check notices
                if self.sending:
                    self.tx += int(200 * step)  # sends and handshake initiations, nothing back
                if now >= self.next_rebuild:
                    self.rebuild()
                    self.next_rebuild = now + 6.2  # the ~6 s cycle, no backoff

    def put(self, key, body):
        if key != "k" * 43:
            return 401, ""
        if not body:
            return 200, "settings left unchanged"
        wg, sel = body["wireguard"], body["provider"]["server_selection"]["wireguard"]
        assert sel["endpoint_ip"] == ENDPOINT
        self.puts.append(body)
        self.peer = {"priv": wg["private_key"], "peer_ip": wg["addresses"][0].removesuffix("/32"),
                     "server_key": sel["public_key"], "port": sel["endpoint_port"]}
        self.rebuild()  # the VPN loop restarts
        self.clock.t += 1.0
        return 200, "running"


class SimHost:
    def __init__(self, clock, gluetun):
        self.clock, self.g = clock, gluetun
        self.keys = 0
        self.pending, self.limit, self.watcher = [], float("inf"), None
        self.inspect_fails = ()  # (from, to): `docker inspect` fails in that window
        self.unreadable = ()  # (from, to): wg0 can't be read in that window

    def fire(self):
        while self.pending and self.clock.t >= self.pending[0][0]:
            self.pending.pop(0)[1]()

    def has(self, tool):
        return True

    def container(self, name):
        if self.inspect_fails and self.inspect_fails[0] <= self.clock.t < self.inspect_fails[1]:
            return "error"  # Docker didn't answer
        return (self.g.pid, self.g.paused) if self.g.running and name == "gluetun-a" else None

    def link(self, pid):
        return (self.g.ifindex, "wireguard") if pid == self.g.pid else None

    def wg_show(self, pid, what):
        if self.unreadable and self.unreadable[0] <= self.clock.t < self.unreadable[1]:
            return None
        if what == "public-key":
            return pub_of(self.g.peer["priv"]) + "\n"
        if what == "latest-handshakes":
            return f"{pub_of('server')}\t{self.g.hs}\n"
        return f"{pub_of('server')}\t{self.g.rx}\t{self.g.tx}\n"

    def genkey(self):
        self.keys += 1
        return key_of(f"new{self.keys}")

    def pubkey(self, priv):
        return pub_of(priv)

    def control_put(self, pid, apikey, body):
        return self.g.put(apikey, body)

    def now(self):
        return self.clock.t

    def mono(self):
        return self.clock.t

    def sleep(self, s):
        """Virtual time: the model moves on, scheduled actions fire, and the watcher is
        stopped at the run's limit (so a restore that never succeeds still ends)."""
        end = self.clock.t + max(0.0, s)
        while self.clock.t < end:
            self.g.advance(min(1.0, end - self.clock.t))
            self.fire()
            if self.clock.t >= self.limit and self.watcher:
                self.watcher.stop = True
                return


class Sim:
    def __init__(self, test, token_file=False, keep_cn=False):
        self.test = test
        self.stack = stack_dir(test)
        if token_file:
            (self.stack / "token").write_text(TOKEN + "\n")
            os.chmod(self.stack / "token", 0o600)
        self.events_path = self.stack / "tunnel-events.jsonl"
        self.clock = Clock()
        self.server = Server()
        self.g = Gluetun(self.clock, self.server)
        self.host = SimHost(self.clock, self.g)
        self.pia = FakePIA(self.server, self.clock)
        self.out = io.StringIO()
        self.args = types.SimpleNamespace(arm="A", stack=str(self.stack), container=None,
                                          login=None if token_file else str(self.stack / "login.json"),
                                          token=str(self.stack / "token") if token_file else None,
                                          events=str(self.events_path))
        self.w = tw.make_watcher(self.args, self.host, self.pia, self.out)
        self.host.watcher = self.w
        self.w.preflight()
        if not keep_cn:  # each test starts as a host did before X-tunnel-watch-cn: no kept name
            self.forget_cn()
        self.w.start_state(self.clock.t)

    def forget_cn(self):
        (self.stack / "secrets" / tw.CN_FILE).unlink(missing_ok=True)
        self.pia.list_calls.clear()

    def run_until(self, t_end, actions=()):
        """The shipped loop (Watcher.run) until virtual time t_end; actions are (time, fn)
        pairs, fired by the fake host's sleep, which also stops the watcher at t_end."""
        self.host.pending = sorted(actions, key=lambda a: a[0])
        self.host.limit = t_end
        self.w.stop = False
        self.w.run()

    def drop(self):
        """PIA forgets the arm's current key."""
        self.server.keys.pop(pub_of(self.g.peer["priv"]), None)

    def records(self, kind=None):
        text = self.events_path.read_text() if self.events_path.exists() else ""
        assert_clean(self.test, text)
        assert_clean(self.test, self.out.getvalue())
        recs = [json.loads(line) for line in text.splitlines()]
        return [r for r in recs if kind is None or r["kind"] == kind]

    def conf(self):
        return tw.parse_conf((self.stack / "secrets" / "wg0.conf").read_text())


class SimulatedTest(unittest.TestCase):
    def test_healthy_tunnel_two_hours_no_trigger_and_hourly_summaries(self):
        s = Sim(self)
        # A benign gluetun rebuild (a health-check blip) at +40 min: the handshake is back at once.
        s.run_until(T0 + 7200, actions=[(T0 + 2400, s.g.rebuild)])
        self.assertEqual(s.records("lost"), [])
        hours = s.records("hour")
        self.assertGreaterEqual(len(hours), 2)
        for h in hours:
            self.assertEqual(h["events"], 0)
            self.assertLessEqual(h["max_handshake_age_s"], 125)
            self.assertLessEqual(h["max_rx_stall_s"], tw.POLL_S + 1)
            self.assertGreater(h["reads"], 0)
            self.assertTrue(h["hour_utc"].endswith(":00:00Z"))
        self.assertEqual(s.server.calls, [])
        self.assertEqual(s.g.puts, [])

    def test_lost_key_same_key_accepted_unchanged_restores_without_a_put(self):
        s = Sim(self)
        s.run_until(T0 + 400, actions=[(T0 + 300, s.drop)])
        lost, = s.records("lost")
        self.assertEqual(lost["trigger"], "rx_stall")
        restored, = s.records("restored")
        self.assertEqual(restored["attempts"], 1)
        self.assertLess(restored["outage_s"], 30)
        self.assertTrue(restored["within_restore_s"])
        self.assertLessEqual(restored["probes_at_risk"], 3)
        self.assertTrue(restored["new_handshake"])
        self.assertFalse(restored["over_clause1"])
        attempt, = s.records("attempt")
        self.assertEqual((attempt["outcome"], attempt["key"], attempt["changed"], attempt["applied"]),
                         ("registered", "current", [], False))
        self.assertEqual(s.g.puts, [])  # gluetun already held this peer
        self.assertEqual(s.conf()["priv"], PRIV)

    def test_current_key_refused_registers_a_new_one_and_swaps_in_place(self):
        s = Sim(self)
        s.server.mode = "refuse_current"
        s.run_until(T0 + 400, actions=[(T0 + 300, s.drop)])
        attempts = s.records("attempt")
        self.assertEqual([(a["key"], a["outcome"]) for a in attempts], [("current", "addkey_refused"),
                                                                       ("new", "registered")])
        self.assertEqual(attempts[0]["pia_status"], "ERROR")
        self.assertEqual(attempts[1]["changed"], ["key"])
        self.assertEqual(attempts[1]["put_http"], 200)
        self.assertTrue(attempts[1]["conf_written"])
        restored, = s.records("restored")
        self.assertLess(restored["outage_s"], 30)  # the round's probe rule: under 3 lost probes
        self.assertEqual(len(s.g.puts), 1)
        self.assertEqual(s.g.pid, 4242)  # no container restart
        conf = s.conf()
        self.assertNotEqual(conf["priv"], PRIV)
        self.assertEqual(conf["priv"], s.g.peer["priv"])
        self.assertEqual((conf["ip"], conf["port"]), (ENDPOINT, 1337))
        mode = stat.S_IMODE(os.stat(s.stack / "secrets" / "wg0.conf").st_mode)
        self.assertEqual(mode, 0o600)
        self.assertEqual(sorted(os.listdir(s.stack / "secrets")), ["gluetun-auth.toml", "wg0.conf"])  # no temp left

    def test_same_key_accepted_with_new_address_and_port_swaps_them(self):
        s = Sim(self)
        s.server.reply_changes = {"peer_ip": PEER_IP2, "port": 1338, "server_key": SERVER_KEY2}
        s.run_until(T0 + 400, actions=[(T0 + 300, s.drop)])
        attempt, = s.records("attempt")
        self.assertEqual((attempt["key"], sorted(attempt["changed"])), ("current", ["peer_ip", "port", "server_key"]))
        body, = s.g.puts
        self.assertEqual(body["wireguard"]["private_key"], PRIV)
        self.assertEqual(body["wireguard"]["addresses"], [f"{PEER_IP2}/32"])
        self.assertEqual(body["provider"]["server_selection"]["wireguard"],
                         {"endpoint_ip": ENDPOINT, "endpoint_port": 1338, "public_key": SERVER_KEY2})
        self.assertEqual(s.conf(), {"peer_ip": PEER_IP2, "priv": PRIV, "server_key": SERVER_KEY2, "ip": ENDPOINT,
                                    "port": 1338})
        self.assertEqual(len(s.records("restored")), 1)

    def test_late_drop_records_both_the_handshake_gap_and_the_short_outage(self):
        """A key lost just before a rekey: class 1's gap (last handshake to the next) is long,
        while the traffic outage, the probe rule's measure, stays short."""
        s = Sim(self)
        s.run_until(T0 + 10)
        last = s.g.hs
        s.run_until(T0 + 400, actions=[(last + 115, s.drop)])
        r, = s.records("restored")
        self.assertGreater(r["handshake_gap_s"], 120)
        self.assertLessEqual(r["handshake_gap_s"], tw.CLAUSE1_S)
        self.assertLess(r["outage_s"], 30)
        self.assertFalse(r["over_clause1"])

    def test_pia_down_retries_notes_the_clause1_breach_once_then_restores(self):
        s = Sim(self)
        back = []
        s.run_until(T0 + 900, actions=[(T0 + 300, lambda: (s.drop(), setattr(s.server, "mode", "down"))),
                                       (T0 + 560, lambda: (setattr(s.server, "mode", "ok"), back.append(1)))])
        failed = s.records("restore_failed")
        self.assertEqual(len(failed), 1)
        self.assertGreaterEqual(failed[0]["handshake_age_s"], tw.CLAUSE1_S)
        attempts = s.records("attempt")
        self.assertGreater(len(attempts), 10)
        self.assertTrue(all(a["outcome"] == "addkey_no_reply" for a in attempts[:-1]))
        gaps = [b[0] - a[0] for a, b in zip(s.server.calls, s.server.calls[1:])]
        self.assertTrue(all(9 <= g <= 13 for g in gaps[:5]), gaps)  # every RETRY_S, not a tight loop
        self.assertEqual(gaps, sorted(gaps))  # then backing off past class 1's 180 s
        self.assertEqual(max(gaps), tw.BACKOFF_MAX_S + 1.5)  # then slower, up to the cap
        self.assertTrue(all(g <= tw.BACKOFF_MAX_S + 2 for g in gaps), gaps)
        r, = s.records("restored")
        self.assertTrue(r["over_clause1"])
        self.assertFalse(r["within_restore_s"])
        self.assertGreater(r["probes_at_risk"], 3)

    def test_an_auth_refusal_fetches_a_new_token_once(self):
        s = Sim(self)
        s.server.tokens = {TOKEN2}  # the cached token expired at PIA
        s.pia.token_values = [TOKEN, TOKEN2]
        s.run_until(T0 + 400, actions=[(T0 + 300, s.drop)])
        self.assertEqual(s.pia.token_calls, 2)  # preflight's, then one refresh
        attempt, = s.records("attempt")
        self.assertEqual(attempt["outcome"], "registered")
        self.assertEqual(len(s.records("restored")), 1)

    def test_a_reply_for_another_server_is_never_applied(self):
        s = Sim(self)
        s.server.mode = "moved"
        s.run_until(T0 + 360, actions=[(T0 + 300, s.drop)])
        attempts = s.records("attempt")
        self.assertTrue(attempts)
        self.assertTrue(all(a["outcome"] == "server_moved" for a in attempts))
        self.assertEqual(s.g.puts, [])
        self.assertEqual(s.conf()["priv"], PRIV)
        self.assertEqual(s.records("restored"), [])

    def test_backstop_on_handshake_age_when_nothing_is_sent(self):
        s = Sim(self)
        s.g.sending = False  # idle: no rx stall can show
        s.run_until(T0 + 400, actions=[(T0 + 100, s.drop)])
        lost = s.records("lost")
        self.assertEqual(lost[0]["trigger"], "handshake_age")
        self.assertGreaterEqual(lost[0]["last_handshake_age_s"], tw.HANDSHAKE_BACKSTOP_S)

    def test_container_gone_ends_the_watch_and_a_pause_holds_it(self):
        s = Sim(self)
        s.run_until(T0 + 600, actions=[(T0 + 100, lambda: setattr(s.g, "paused", True)),
                                       (T0 + 105, s.drop),
                                       (T0 + 400, lambda: setattr(s.g, "running", False))])
        self.assertEqual(s.records("lost"), [])  # paused (a leak test): never restored under it
        self.assertEqual(s.records("stop")[0]["reason"], "container_gone")
        self.assertLess(s.clock.t, T0 + 400 + tw.GONE_AFTER_S + 5)
        self.assertGreater(sum(h["paused"] for h in s.records("hour")), 100)

    def test_drill_registers_a_new_key_and_swaps(self):
        s = Sim(self)
        s.run_until(T0 + 30)
        s.host.limit, s.w.stop = T0 + 300, False
        ok = s.w.restore("drill", force_new_key=True)
        self.assertTrue(ok)
        attempt, = s.records("attempt")
        self.assertEqual((attempt["key"], attempt["changed"]), ("new", ["key"]))
        r, = s.records("restored")
        self.assertTrue(r["new_handshake"])
        self.assertNotEqual(s.conf()["priv"], PRIV)

    def test_drill_refused_never_counts_the_old_key_as_restored(self):
        s = Sim(self)
        s.server.mode = "down"
        s.run_until(T0 + 30)
        s.host.limit, s.w.stop = T0 + 300, False
        self.assertFalse(s.w.restore("drill", force_new_key=True))
        self.assertEqual(s.records("restored"), [])
        self.assertEqual(s.records("gave_up")[0]["reason"], "drill_attempts")


class SimulatedMoreTest(unittest.TestCase):
    def test_a_late_rekey_while_traffic_flows_is_no_loss(self):
        """Received traffic proves the peer holds the key: a handshake past the backstop's age
        alone never triggers (the self-review's B1)."""
        s = Sim(self)
        s.g.rekey = False
        s.run_until(T0 + 900)
        self.assertEqual(s.records("lost"), [])
        self.assertEqual(s.server.calls, [])
        self.assertGreater(max(h["max_handshake_age_s"] for h in s.records("hour")), 800)

    def test_a_docker_hiccup_doesnt_end_the_watch(self):
        s = Sim(self)
        s.host.inspect_fails = (T0 + 100, T0 + 100 + tw.GONE_AFTER_S - 4)
        s.run_until(T0 + 400, actions=[(T0 + 300, s.drop)])
        self.assertEqual(s.records("stop"), [])
        self.assertEqual(len(s.records("restored")), 1)

    def test_a_replaced_container_ends_the_watch(self):
        s = Sim(self)
        s.run_until(T0 + 400, actions=[(T0 + 100, lambda: setattr(s.g, "pid", 999))])
        self.assertEqual(s.records("stop")[0]["reason"], "container_replaced")
        self.assertLess(s.clock.t, T0 + 110)
        self.assertTrue(s.records("hour")[-1]["partial"])

    def test_keys_capped_and_retries_back_off_when_traffic_never_returns(self):
        s = Sim(self)
        s.server.blackhole = True
        s.run_until(T0 + 3600, actions=[(T0 + 300, s.drop)])
        new_keys = [a for a in s.records("attempt") if a.get("key") == "new" and a["outcome"] == "registered"]
        self.assertEqual(len(new_keys), tw.MAX_NEW_KEYS)
        self.assertEqual(len(s.g.puts), tw.MAX_NEW_KEYS)
        self.assertEqual(len(s.records("new_key_cap")), 1)
        self.assertEqual(len(s.records("restore_failed")), 1)
        calls = [t for t, _ in s.server.calls]
        gaps = [b - a for a, b in zip(calls, calls[1:])]
        self.assertGreaterEqual(max(gaps), tw.BACKOFF_MAX_S)
        self.assertLess(len(calls), 80)  # about 3,300 s at up to 60 s apart, not every 10 s
        self.assertEqual(s.records("gave_up")[-1]["reason"], "stopped")
        self.assertGreater(s.records("gave_up")[-1]["probes_at_risk"], 300)

    def test_an_unexpected_error_is_recorded_and_the_watch_goes_on(self):
        s = Sim(self)
        real, calls = s.host.link, []

        def flaky(pid):
            calls.append(1)
            if len(calls) == 20:
                raise RuntimeError(f"at {ENDPOINT}")  # its message never reaches the record
            return real(pid)

        s.host.link = flaky
        s.run_until(T0 + 400, actions=[(T0 + 300, s.drop)])
        err, = s.records("error")
        self.assertEqual(err["error"], "RuntimeError")
        self.assertEqual(len(s.records("restored")), 1)

    def test_token_file_mode(self):
        s = Sim(self, token_file=True)
        s.run_until(T0 + 400, actions=[(T0 + 300, s.drop)])
        self.assertEqual(s.pia.token_calls, 0)
        self.assertEqual(len(s.records("restored")), 1)
        (s.stack / "token").write_text("x\n")  # not a token's form: refused
        self.assertIsNone(s.w.get_token(refresh=True))

    def test_a_changed_gateway_is_recorded(self):
        s = Sim(self)
        real = s.pia.addkey

        def with_vip(*a):
            r = real(*a)
            if r.ok:
                r.fields["gateway"] = "10.0.0.1" if len(s.server.calls) == 1 else "10.0.0.2"
            return r

        s.pia.addkey = with_vip
        s.run_until(T0 + 400, actions=[(T0 + 100, s.drop), (T0 + 250, s.drop)])
        flags = [a["gateway_changed"] for a in s.records("attempt") if "gateway_changed" in a]
        self.assertEqual(flags, [False, True])

    def test_a_put_without_an_answer_is_sent_again(self):
        s = Sim(self)
        s.server.mode = "refuse_current"
        real, n = s.g.put, []

        def lost_reply(key, body):
            n.append(1)
            res = real(key, body)
            return (0, "") if len(n) == 1 else res  # applied, but the answer was lost

        s.g.put = lost_reply
        s.run_until(T0 + 400, actions=[(T0 + 300, s.drop)])
        outcomes = [a["outcome"] for a in s.records("attempt")]
        self.assertIn("put_failed", outcomes)
        self.assertEqual(len(s.records("restored")), 1)
        self.assertEqual(s.conf()["priv"], s.g.peer["priv"])


class RunnerReviewTest(unittest.TestCase):
    """The runner's review of 01a34fbd: each finding, through the shipped loop."""

    def test_b1_retries_wait_after_the_key_cap_when_pia_refuses_and_puts_fail(self):
        s = Sim(self)
        s.server.mode = "refuse_current"
        real = s.g.put
        s.g.put = lambda key, body: (400, "") if body else real(key, body)  # gluetun refuses every swap
        s.run_until(T0 + 1500, actions=[(T0 + 300, s.drop)])
        self.assertEqual(len(s.records("new_key_cap")), 1)
        calls = [t for t, _ in s.server.calls]
        gaps = [b - a for a, b in zip(calls, calls[1:])]
        self.assertLessEqual(len([g for g in gaps if g < tw.RETRY_S]), 1)  # only the first refusal skips the wait
        self.assertLess(len(calls), 60)

    def test_i1_an_unreadable_wg0_on_a_healthy_tunnel_is_no_loss(self):
        s = Sim(self)
        s.host.unreadable = (T0 + 100, T0 + 400)
        s.run_until(T0 + 600)
        self.assertEqual(s.records("lost"), [])
        self.assertEqual(s.server.calls, [])
        self.assertEqual(s.g.puts, [])
        self.assertEqual(len(s.records("unreadable")), 1)
        back, = s.records("readable")
        self.assertIsNone(back["over_clause1"])  # N3: a healthy tunnel's unseen span is unknown, never a void day
        self.assertGreater(back["handshake_gap_max_s"], tw.CLAUSE1_S)
        hours = s.records("hour")
        self.assertGreater(sum(h["unread"] for h in hours), 100)
        self.assertLessEqual(max(h["max_handshake_age_s"] for h in hours), 125)
        self.assertGreater(max(h["max_unseen_gap_s"] for h in hours), tw.CLAUSE1_S)

    def test_n3_a_short_unseen_span_rules_a_gap_out(self):
        s = Sim(self)
        s.host.unreadable = (T0 + 100, T0 + 150)
        s.run_until(T0 + 400)
        back, = s.records("readable")
        self.assertIsNone(back["handshake_gap_max_s"])  # no new handshake inside the span yet
        self.assertLess(back["handshake_age_s"], tw.CLAUSE1_S)
        self.assertIs(back["over_clause1"], False)  # the age bounds the span: no class-1 gap
        s2 = Sim(self)
        s2.host.unreadable = (T0 + 60, T0 + 160)  # spans a rekey: a bound under 180 s
        s2.run_until(T0 + 400)
        back, = s2.records("readable")
        self.assertLessEqual(back["handshake_gap_max_s"], tw.CLAUSE1_S)
        self.assertIs(back["over_clause1"], False)

    def test_i1_a_restore_that_loses_sight_of_wg0_stops_without_churning_keys(self):
        s = Sim(self)
        s.run_until(T0 + 900, actions=[(T0 + 300, lambda: (s.drop(), setattr(s.server, "blackhole", True))),
                                       (T0 + 330, lambda: setattr(s.host, "unreadable", (T0 + 330, T0 + 1000)))])
        self.assertEqual(s.records("gave_up")[0]["reason"], "unreadable")
        self.assertEqual(s.records("restore_failed"), [])
        self.assertLessEqual(len(s.g.puts), 2)
        self.assertEqual(len(s.records("lost")), 1)  # no new restore while it can't be read

    def test_i2_a_lost_answer_then_a_refusal_keeps_the_peer_gluetun_holds(self):
        s = Sim(self)
        s.server.mode = "refuse_current"
        s.server.blackhole = True
        real, n = s.g.put, []

        def put(key, body):
            if not body:
                return real(key, body)
            n.append(1)
            if len(n) == 1:
                real(key, body)  # applied, but the answer was lost
                return 0, ""
            if len(n) == 2:
                s.host.pending.append((s.clock.t + 5, lambda: setattr(s.server, "blackhole", False)))
                return 400, ""  # refused: nothing applied
            return real(key, body)

        s.g.put = put
        s.run_until(T0 + 500, actions=[(T0 + 300, s.drop)])
        self.assertEqual([a["outcome"] for a in s.records("attempt") if a["outcome"] != "not_back_after_register"][:3],
                         ["addkey_refused", "put_failed", "put_failed"])
        self.assertEqual(len(s.records("restored")), 1)
        self.assertEqual(s.conf()["priv"], s.g.peer["priv"])  # the file holds the key gluetun runs
        self.assertNotEqual(s.conf()["priv"], PRIV)

    def test_restore_failed_without_any_handshake_seen(self):
        s = Sim(self)
        s.drop()
        s.server.mode = "down"  # down before any handshake was ever seen
        s.g.hs, s.w.last_hs = 0, None
        s.run_until(T0 + 700)
        failed, = s.records("restore_failed")
        self.assertIsNone(failed["handshake_age_s"])
        self.assertGreater(failed["outage_s"], tw.CLAUSE1_S)
        calls = [t for t, _ in s.server.calls]
        self.assertGreaterEqual(max(b - a for a, b in zip(calls, calls[1:])), 2 * tw.RETRY_S)  # backing off

    def test_an_unwritable_events_file_never_stops_a_restore(self):
        s = Sim(self)
        s.events_path.mkdir()  # every write now fails
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            s.run_until(T0 + 400, actions=[(T0 + 300, s.drop)])
        self.assertIn("events file not written", err.getvalue())
        self.assertIn('"kind":"restored"', s.out.getvalue())


class RunnerReReviewTest(RestoresSignals):
    """The runner's re-review of 7deebfaf."""

    def test_n1_a_gap_closed_out_of_sight_is_still_recorded(self):
        """Reads fail from T0+95 to T0+600; PIA drops the key at T0+100 and takes it back at
        T0+450 (the reviewer's probe)."""
        s = Sim(self)
        original = dict(s.server.keys)
        s.host.unreadable = (T0 + 95, T0 + 600)
        s.run_until(T0 + 900, actions=[(T0 + 100, s.drop), (T0 + 450, lambda: s.server.keys.update(original))])
        self.assertEqual(s.records("lost"), [])  # nothing restored on what couldn't be read
        back, = s.records("readable")
        self.assertGreater(back["handshake_gap_max_s"], tw.CLAUSE1_S)
        self.assertIsNone(back["over_clause1"])  # a bound over 180 s can't rule a gap in or out
        self.assertGreater(back["unread_s"], 400)
        hours = s.records("hour")
        self.assertGreater(max(h["max_unseen_gap_s"] for h in hours), tw.CLAUSE1_S)
        self.assertLessEqual(max(h["max_handshake_age_s"] for h in hours), 125)  # observed ages only

    def test_n2_watch_retries_a_passing_start_problem_with_back_off(self):
        s = Sim(self)
        real, n = s.pia.server_name, []
        # Three whole start-up lookups fail (each its CN_LOOKUP_TRIES fetches), then one passes.
        s.pia.server_name = lambda ip: (n.append(s.clock.t), None)[1] if len(n) < 3 * tw.CN_LOOKUP_TRIES else real(ip)
        saved = {sig: signal.getsignal(sig) for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)}
        self.addCleanup(lambda: [signal.signal(k, v) for k, v in saved.items()])
        s.host.pending = [(T0 + 600, lambda: setattr(s.g, "running", False))]  # 3 lookups of 110 s, waits of 70 s
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            self.assertEqual(tw.cmd_watch(s.args, s.host, s.pia, io.StringIO()), 0)
        self.assertEqual(err.getvalue().count("trying again"), 3)
        gaps = [round(b - a) for a, b in zip(n, n[1:])]
        k = tw.CN_LOOKUP_TRIES
        self.assertEqual(gaps[:k - 1], [tw.CN_LOOKUP_GAP_S] * (k - 1))  # inside one lookup
        self.assertEqual([gaps[k - 1], gaps[2 * k - 1]], [10, 20])  # between start attempts: doubling
        self.assertLessEqual(s.pia.token_calls, 3)  # the shared login, at most once per try that got that far

    def test_n2_a_fatal_start_problem_still_exits_3(self):
        s = Sim(self)
        s.g.put = lambda key, body: (401, "")
        with self.assertRaises(tw.Fail) as e:
            tw.cmd_watch(s.args, s.host, s.pia, io.StringIO())
        self.assertEqual((e.exception.code, e.exception.transient), (3, False))

    def test_no_attempt_while_docker_inspect_fails(self):
        s = Sim(self)
        s.run_until(T0 + 600, actions=[(T0 + 300, lambda: (s.drop(), setattr(s.server, "blackhole", True))),
                                       (T0 + 312, lambda: setattr(s.host, "inspect_fails", (T0 + 312, T0 + 326)))])
        self.assertTrue(s.server.calls)
        self.assertFalse([t for t, _ in s.server.calls if T0 + 312 < t < T0 + 326])

    def test_a_bad_events_path_fails_at_launch(self):
        s = Sim(self)
        s.events_path.mkdir()
        with self.assertRaisesRegex(tw.Fail, "events file"):
            tw.cmd_drill(s.args, s.host, s.pia, io.StringIO())

    def test_settle_live_matches_any_unanswered_put(self):
        s = Sim(self)
        a, b = ({**s.w.live, "priv": key_of(x)} for x in ("a", "b"))
        s.w.sent, s.w.live_unsure = [a, b], True
        s.g.peer["priv"] = a["priv"]  # gluetun took the first unanswered one
        s.w.settle_live()
        self.assertEqual((s.w.live["priv"], s.w.live_unsure, s.w.sent), (a["priv"], False, []))


class RunnerLastRoundTest(RestoresSignals):
    """The runner's review of 234ffcfd."""

    def test_docker_not_answering_ends_the_watch_non_zero(self):
        s = Sim(self)
        s.host.inspect_fails = (T0 + 100, T0 + 200)
        s.run_until(T0 + 400)
        self.assertEqual(s.records("stop")[0]["reason"], "docker_not_answering")
        self.assertEqual(s.w.exit_code, 5)  # the restart loop starts it again
        self.assertLess(s.clock.t, T0 + 100 + tw.GONE_AFTER_S + 5)

    def test_a_stopped_gluetun_ends_the_watch_at_once(self):
        s = Sim(self)
        s.run_until(T0 + 400, actions=[(T0 + 100, lambda: setattr(s.g, "running", False))])
        self.assertEqual(s.records("stop")[0]["reason"], "container_gone")
        self.assertEqual(s.w.exit_code, 0)
        self.assertLess(s.clock.t, T0 + 100 + tw.POLL_S + 2)

    def _watch(self, s, err):
        saved = {sig: signal.getsignal(sig) for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)}
        self.addCleanup(lambda: [signal.signal(k, v) for k, v in saved.items()])
        with contextlib.redirect_stderr(err):
            return tw.cmd_watch(s.args, s.host, s.pia, io.StringIO())

    def test_local_start_problems_retry_every_10_s_without_doubling(self):
        s = Sim(self)
        real, n = s.host.link, []
        s.host.link = lambda pid: (n.append(s.clock.t), None)[1] if len(n) < 4 else real(pid)
        s.host.pending = [(T0 + 200, lambda: setattr(s.g, "running", False))]
        err = io.StringIO()
        self.assertEqual(self._watch(s, err), 0)
        self.assertEqual(err.getvalue().count("trying again in 10 s"), 4)
        self.assertEqual([round(b - a) for a, b in zip(n, n[1:])], [10, 10, 10])

    def test_a_signal_during_the_start_retries_ends_it(self):
        s = Sim(self)
        s.pia.server_name = lambda ip: None  # remote and failing: waits grow
        s.host.pending = [(T0 + 25, lambda: os.kill(os.getpid(), signal.SIGTERM))]
        t = s.clock.t
        self.assertEqual(self._watch(s, io.StringIO()), 0)
        self.assertLess(s.clock.t - t, 40)  # stopped within a read, not after the 40 s wait

    def test_a_bad_events_path_costs_no_token(self):
        s = Sim(self)
        s.events_path.mkdir()
        before = s.pia.token_calls
        with self.assertRaisesRegex(tw.Fail, "events file"):
            self._watch(s, io.StringIO())
        self.assertEqual(s.pia.token_calls, before)


class CommandTest(RestoresSignals):
    def test_drill_exit_codes_and_rollback(self):
        s = Sim(self)
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(tw.cmd_drill(s.args, s.host, s.pia, io.StringIO()), 0)
        self.assertTrue(out.getvalue().startswith("OK: arm A: drill"))
        self.assertEqual([r["kind"] for r in s.records()][:2], ["start", "drill"])
        first = s.conf()["priv"]
        self.assertNotEqual(first, PRIV)
        s2 = Sim(self)
        s2.server.blackhole = True  # registrations taken, traffic never returns
        s2.host.limit = T0 + 600
        with contextlib.redirect_stderr(err):
            self.assertEqual(tw.cmd_drill(s2.args, s2.host, s2.pia, io.StringIO()), 1)
        self.assertIn("the original key is NOT back", err.getvalue())
        assert_clean(self, out.getvalue() + err.getvalue())
        rb, = s2.records("rolled_back")
        self.assertFalse(rb["ok"])  # the blackhole takes the original key too
        self.assertEqual(s2.g.peer["priv"], PRIV)  # but gluetun holds the original peer again
        self.assertEqual(s2.conf()["priv"], PRIV)

    def test_one_watch_or_drill_per_arm(self):
        s = Sim(self)
        fd = tw.take_lock(s.stack)
        self.addCleanup(os.close, fd)
        with self.assertRaisesRegex(tw.Fail, "another drill or watch"):
            tw.cmd_drill(s.args, s.host, s.pia, io.StringIO())

    def test_watch_records_start_and_stop(self):
        s = Sim(self)
        saved = {sig: signal.getsignal(sig) for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)}
        self.addCleanup(lambda: [signal.signal(k, v) for k, v in saved.items()])
        s.host.pending = [(T0 + 50, lambda: setattr(s.g, "running", False))]
        self.assertEqual(tw.cmd_watch(s.args, s.host, s.pia, io.StringIO()), 0)
        kinds = [r["kind"] for r in s.records()]
        self.assertEqual(kinds[0], "start")
        self.assertIn("stop", kinds)
        self.assertEqual(kinds[-1], "hour")
        self.assertEqual(signal.getsignal(signal.SIGHUP), signal.SIG_IGN)


class KeptNameTest(RestoresSignals):
    """X-tunnel-watch-cn: PIA's server list returns a varying subset, so the start-up lookup
    retries within a bound, and a found name is kept beside the stack's secrets."""

    def kept(self, s):
        return s.stack / "secrets" / tw.CN_FILE

    def check_kept_file(self, s, ip=ENDPOINT, cn=CN):
        path = self.kept(s)
        self.assertEqual(stat.S_IMODE(path.lstat().st_mode), 0o600)
        text = path.read_text()
        assert_clean(self, text, extra=(ip,))  # the endpoint is never kept in clear
        self.assertEqual(tw.read_kept_cn(path, "k" * 43, ip), (cn, None))
        self.assertEqual(sorted(os.listdir(s.stack / "secrets")),
                         sorted([tw.CN_FILE, "gluetun-auth.toml", "wg0.conf"]))  # no temp left

    def events_text(self, s):
        text = s.events_path.read_text()
        self.assertNotIn(CN, text)  # times, counts and words only: never the name
        return text

    def test_a_server_listed_only_on_the_kth_fetch_is_found(self):
        s = Sim(self)
        real, n = s.pia.server_name, []
        s.pia.server_name = lambda ip: (n.append(s.clock.t), None)[1] if len(n) < 4 else real(ip)
        t = s.clock.t
        s.w.preflight()
        self.assertEqual(s.w.cn, CN)
        self.assertEqual(len(n) + len(s.pia.list_calls), 5)
        self.assertEqual(round(s.clock.t - t), 4 * tw.CN_LOOKUP_GAP_S)
        self.assertEqual(s.w.cn_info, {"cn_source": "list", "cn_fetches": 5, "cn_lookup_s": 40.0,
                                       "cn_kept_ignored": None})
        self.check_kept_file(s)

    def test_a_server_never_listed_fails_as_before_within_the_bound(self):
        s = Sim(self)
        n = []
        s.pia.server_name = lambda ip: n.append(s.clock.t)  # None: never listed
        t = s.clock.t
        with self.assertRaisesRegex(tw.Fail, "isn't in PIA's server list") as e:
            s.w.preflight()
        self.assertEqual((e.exception.code, e.exception.transient, e.exception.local), (3, True, False))
        self.assertEqual(len(n), 12)  # the brief's bound: about 12 fetches over at most about 2 min
        self.assertLessEqual(n[-1] - t, 120)
        self.assertFalse(self.kept(s).exists())

    def test_slow_fetches_start_no_new_fetch_past_the_bound(self):
        s = Sim(self)
        n = []

        def slow(ip):
            n.append(s.clock.t)
            s.clock.t += 15  # each fetch runs into its timeout
        s.pia.server_name = slow
        t = s.clock.t
        with self.assertRaises(tw.Fail):
            s.w.preflight()
        self.assertEqual([round(x - t) for x in n], [0, 25, 50, 75, 100])
        self.assertLessEqual(s.clock.t - t, tw.CN_LOOKUP_BOUND_S + 15)

    def test_a_stop_during_the_lookup_ends_it_at_once(self):
        s = Sim(self)
        n = []

        def unlisted(ip):  # never listed; a stop arrives with the 2nd fetch
            n.append(s.clock.t)
            s.w.stop = len(n) >= 2
        s.pia.server_name = unlisted
        t = s.clock.t
        with self.assertRaises(tw.Fail):
            s.w.preflight()
        self.assertEqual(len(n), 2)  # not CN_LOOKUP_TRIES
        self.assertLessEqual(s.clock.t - t, tw.CN_LOOKUP_GAP_S)  # the fake clock didn't run on to the bound

    def test_a_signal_mid_lookup_ends_a_watch_start_with_0(self):
        s = Sim(self)
        n = []
        s.pia.server_name = lambda ip: n.append(s.clock.t)  # never listed
        s.host.pending = [(T0 + 15, lambda: os.kill(os.getpid(), signal.SIGTERM))]  # between the 2nd and 3rd fetch
        t = s.clock.t
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(tw.cmd_watch(s.args, s.host, s.pia, io.StringIO()), 0)
        self.assertEqual(len(n), 2)
        self.assertLess(s.clock.t - t, 2 * tw.CN_LOOKUP_GAP_S)

    def test_the_kept_name_is_reused_by_check_then_drill_then_watch(self):
        s = Sim(self)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(tw.cmd_check(s.args, s.host, s.pia), 0)
        self.assertEqual(out.getvalue(), "OK: arm A: kernel WireGuard readable, server listed, gluetun's control key "
                                         "accepted, PIA token obtained\n")  # unchanged
        self.assertEqual(len(s.pia.list_calls), 1)
        self.check_kept_file(s)
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(tw.cmd_drill(s.args, s.host, s.pia, io.StringIO()), 0)
        s.host.pending = [(s.clock.t + 50, lambda: setattr(s.g, "running", False))]
        self.assertEqual(tw.cmd_watch(s.args, s.host, s.pia, io.StringIO()), 0)
        self.assertEqual(len(s.pia.list_calls), 1)  # neither looked the list up again
        drill, watch = s.records("start")
        kept = {"cn_source": "kept", "cn_fetches": 0, "cn_lookup_s": 0.0, "cn_kept_ignored": None}
        self.assertEqual({k: drill[k] for k in kept}, kept)
        self.assertEqual({k: watch[k] for k in kept}, kept)
        # The fields are added; the start records' existing fields are as before.
        self.assertEqual(drill["mode"], "drill")
        self.assertEqual(watch["mode"], "watch")
        self.assertEqual((watch["poll_s"], watch["rx_stall_s"]), (tw.POLL_S, tw.RX_STALL_S))
        self.assertIn("watcher_sha256", drill)
        self.events_text(s)

    def test_a_start_that_looked_the_list_up_records_its_fetches(self):
        s = Sim(self)
        real, n = s.pia.server_name, []
        s.pia.server_name = lambda ip: (n.append(1), None)[1] if len(n) < 2 else real(ip)
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(tw.cmd_drill(s.args, s.host, s.pia, io.StringIO()), 0)
        start, = s.records("start")
        self.assertEqual((start["cn_source"], start["cn_fetches"], start["cn_lookup_s"]), ("list", 3, 20.0))
        self.events_text(s)

    def test_a_watch_start_retried_after_its_lookup_keeps_the_lookups_record(self):
        s = Sim(self)
        real, n = s.pia.server_name, []
        s.pia.server_name = lambda ip: (n.append(1), None)[1] if len(n) < 2 else real(ip)
        s.pia.token_calls, s.pia.token_values = 0, [None, TOKEN]  # the first start fails at the token
        s.host.pending = [(s.clock.t + 200, lambda: setattr(s.g, "running", False))]
        with contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(tw.cmd_watch(s.args, s.host, s.pia, io.StringIO()), 0)
        self.assertEqual(err.getvalue().count("trying again"), 1)
        start, = s.records("start")  # the second start used the kept name; the lookup stays recorded
        self.assertEqual((start["cn_source"], start["cn_fetches"], start["cn_lookup_s"]), ("list", 3, 20.0))

    def test_a_just_listed_name_that_fails_the_certificate_check_is_dropped(self):
        s = Sim(self)
        s.pia.server_name = lambda ip: "catest999"  # the list's name, not the certificate's
        s.w.preflight()
        self.assertEqual(s.w.cn_source, "list")
        self.assertTrue(self.kept(s).exists())
        r = s.w.register(s.w.live, PRIV, pub_of(PRIV))
        self.assertEqual(r.code, "certificate_name")
        self.assertFalse(self.kept(s).exists())  # the next start doesn't reuse it

    def test_a_kept_file_rewritten_since_with_another_name_is_left(self):
        s = Sim(self)
        s.pia.server_name = lambda ip: "catest999"
        s.w.preflight()
        tw.write_kept_cn(self.kept(s), "k" * 43, ENDPOINT, CN)  # a later `check` found the right name
        self.assertEqual(s.w.register(s.w.live, PRIV, pub_of(PRIV)).code, "certificate_name")
        self.assertEqual(tw.read_kept_cn(self.kept(s), "k" * 43, ENDPOINT), (CN, None))

    def test_a_new_wg0_conf_ignores_the_kept_name(self):
        s = Sim(self, keep_cn=True)
        other = "192.0.2.11"
        (s.stack / "secrets" / "wg0.conf").write_text(
            tw.CONF.format(priv=PRIV, peer_ip=PEER_IP, server_key=SERVER_KEY, ip=other, port=1337))
        s.pia.list_calls.clear()
        s.pia.server_name = lambda ip: (s.pia.list_calls.append(s.clock.t), "catest402" if ip == other else None)[1]
        s.w.preflight()
        self.assertEqual(s.w.cn, "catest402")
        self.assertEqual((s.w.cn_info["cn_source"], s.w.cn_info["cn_kept_ignored"]), ("list", "tie"))
        self.check_kept_file(s, ip=other, cn="catest402")
        s.w.preflight()  # and that one is kept in turn
        self.assertEqual((s.w.cn, s.w.cn_source, len(s.pia.list_calls)), ("catest402", "kept", 1))

    def test_a_bad_kept_file_means_a_fresh_lookup(self):
        s = Sim(self, keep_cn=True)
        path = self.kept(s)
        good = json.loads(path.read_text())

        def text(**kw):
            return json.dumps({**good, **kw})

        cases = [
            ("another name, the tie kept", text(cn="catest999"), 0o600, "tie"),
            ("an edited tie", text(tie="0" * 64), 0o600, "tie"),
            ("too large", text() + " " * tw.CN_FILE_MAX, 0o600, "size"),
            ("readable by others", text(), 0o644, "mode"),
            ("not JSON", "{", 0o600, "form"),
            ("an extra key", json.dumps({**good, "ip": "x"}), 0o600, "form"),
            ("v true", text(v=True), 0o600, "form"),
            ("v a float", text(v=1.0), 0o600, "form"),
            ("another version", text(v=2), 0o600, "form"),
            ("not a hostname", text(cn="Bad_Name!"), 0o600, "form"),
            ("a list", "[]", 0o600, "form"),
            ("not UTF-8", b"\xff\xfe", 0o600, "file"),
            ("a link", None, None, "file"),
        ]
        for what, body, mode, reason in cases:
            with self.subTest(what):
                path.unlink()
                if body is None:
                    real = s.stack / "kept-copy"
                    real.write_text(text())
                    os.chmod(real, 0o600)
                    path.symlink_to(real)
                else:
                    path.write_bytes(body if isinstance(body, bytes) else body.encode())
                    os.chmod(path, mode)
                s.pia.list_calls.clear()
                s.w.preflight()  # never a crash
                self.assertEqual(s.w.cn, CN)
                self.assertEqual(len(s.pia.list_calls), 1)
                self.assertEqual(s.w.cn_info["cn_kept_ignored"], reason)
                self.assertFalse(path.is_symlink())  # replaced, not followed
                self.assertEqual(tw.read_kept_cn(path, "k" * 43, ENDPOINT), (CN, None))
                self.assertEqual(stat.S_IMODE(path.lstat().st_mode), 0o600)

    def test_a_kept_name_that_fails_the_certificate_check_fails_closed(self):
        s = Sim(self)
        tw.write_kept_cn(self.kept(s), "k" * 43, ENDPOINT, "catest999")  # tied right, but not the server's name
        s.w.preflight()
        self.assertEqual((s.w.cn, s.w.cn_source), ("catest999", "kept"))
        keys = dict(s.server.keys)
        s.run_until(T0 + 300, actions=[(T0 + 100, s.drop)])
        self.assertEqual(s.records("restored"), [])  # never registered against a name PIA's certificate lacks
        outcomes = {a["outcome"] for a in s.records("attempt")}
        self.assertEqual(outcomes - {"not_back_after_register"}, {"addkey_certificate_name"})
        self.assertEqual(len(s.server.keys), len(keys) - 1)  # PIA took no key
        self.assertFalse(self.kept(s).exists())  # dropped: the next start looks it up again
        self.assertEqual(s.w.cn_source, "dropped")
        s.w.stop = False  # run_until stopped it at its limit
        s.w.preflight()
        self.assertEqual((s.w.cn, s.w.cn_source), (CN, "list"))
        self.check_kept_file(s)


class ParserPropertyTest(unittest.TestCase):
    """The two parsers of PIA's untrusted replies never raise, and accept only well-formed
    answers (standards §2: parsers of untrusted input get property tests)."""

    @staticmethod
    def garbage(rng, depth=0):
        pick = rng.randrange(9 if depth < 4 else 5)
        if pick == 0:
            return rng.choice([None, True, False, 0, -1, 1337, 70000, 1.5])
        if pick == 1:
            return rng.choice(["", "OK", "ERROR", ENDPOINT, PEER_IP + "/32", SERVER_KEY, "x" * 300, "\u0000", CN])
        if pick == 2:
            return "".join(chr(rng.randrange(1, 0x3000)) for _ in range(rng.randrange(20)))
        if pick in (3, 4):
            return rng.randrange(-5, 70000)
        if pick in (5, 6):
            keys = ["status", "server_key", "server_port", "peer_ip", "server_ip", "server_vip", "message", "regions",
                    "servers", "wg", "ip", "cn", "id"]
            return {rng.choice(keys): ParserPropertyTest.garbage(rng, depth + 1) for _ in range(rng.randrange(6))}
        return [ParserPropertyTest.garbage(rng, depth + 1) for _ in range(rng.randrange(4))]

    def test_the_kept_name_reader_never_raises_and_accepts_only_its_own_form(self):
        """The kept server-name file is untrusted input too (X-tunnel-watch-cn): random bytes,
        random JSON and near-misses of its form never raise, and only a file tied to this
        endpoint with the stack's key gives a name."""
        import random
        rng = random.Random(20261206)
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d, True)
        path, key = d / tw.CN_FILE, "k" * 43
        good = {"v": 1, "cn": CN, "tie": tw.cn_tie(key, ENDPOINT, CN)}
        for i in range(1500):
            pick = i % 4
            if pick == 0:
                body = bytes(rng.randrange(256) for _ in range(rng.randrange(80)))
            elif pick == 1:
                body = json.dumps(self.garbage(rng)).encode()
            elif pick == 2:  # a near-miss: one field replaced with garbage, or one more key
                doc = dict(good)
                doc[rng.choice(["v", "cn", "tie", "extra"])] = self.garbage(rng)
                body = json.dumps(doc).encode()
            else:
                body = json.dumps(good).encode()
            path.write_bytes(body)
            os.chmod(path, 0o600)
            cn, reason = tw.read_kept_cn(path, key, ENDPOINT)
            self.assertTrue((cn is None) != (reason is None), body)
            if cn is not None:
                self.assertEqual(json.loads(body), good)
                self.assertEqual(cn, CN)
            self.assertEqual(tw.read_kept_cn(path, "j" * 43, ENDPOINT)[0], None)  # another stack's key
            self.assertEqual(tw.read_kept_cn(path, key, "192.0.2.99")[0], None)  # another server

    def test_addkey_and_server_list_never_raise(self):
        import random
        rng = random.Random(20261204)
        good = {"status": "OK", "server_key": SERVER_KEY, "server_port": 1337, "peer_ip": PEER_IP, "server_ip": ENDPOINT}
        for i in range(3000):
            g = self.garbage(rng)
            if i % 3 == 0 and isinstance(g, dict):
                g = {**good, **g}
            body = json.dumps(g).encode() if rng.random() < 0.9 else bytes(rng.randrange(256) for _ in range(40))
            status = rng.choice([200, 200, 201, 400, 401, 500])
            r = tw.parse_addkey(status, body)
            if r.ok:
                self.assertTrue(200 <= status < 300)
                self.assertRegex(r.fields["server_key"], tw.WGKEY.pattern)
                self.assertTrue(tw.valid_ipv4(r.fields["peer_ip"]))
                self.assertTrue(1 <= r.fields["port"] <= 65535)
            name = tw.parse_server_list(body + b"\nSIG", ENDPOINT)
            self.assertTrue(name is None or tw.HOSTNAME.fullmatch(name))
        self.assertFalse(tw.parse_addkey(200, b"[" * 100000 + b"]" * 100000).ok)  # deep nesting
        self.assertIsNone(tw.parse_server_list(b'{"regions":' + b"[" * 100000, ENDPOINT))


# ------------------------------------------------------------------ files and outputs
class FilesTest(unittest.TestCase):
    def test_conf_round_trip_and_refusals(self):
        d = stack_dir(self)
        p = d / "secrets" / "wg0.conf"
        c = tw.parse_conf(p.read_text())
        self.assertEqual(c, {"peer_ip": PEER_IP, "priv": PRIV, "server_key": SERVER_KEY, "ip": ENDPOINT, "port": 1337})
        tw.write_conf(p, {**c, "port": 1338})
        self.assertEqual(tw.parse_conf(p.read_text())["port"], 1338)
        self.assertEqual(p.read_text(), conf_text(port=1338))
        for bad in (conf_text().replace("1337", "70000"), conf_text().replace(PEER_IP, "10.1.2"),
                    conf_text().replace("Endpoint", "#Endpoint"), conf_text() + "PrivateKey = " + PRIV + "\n"):
            with self.assertRaises(tw.Fail) as e:
                tw.parse_conf(bad)
            assert_clean(self, str(e.exception))

    def test_private_files_refused_when_readable_or_linked(self):
        d = stack_dir(self)
        p = d / "secrets" / "wg0.conf"
        os.chmod(p, 0o644)
        with self.assertRaisesRegex(tw.Fail, "0600"):
            tw.read_private(p, "wg0.conf")
        os.chmod(p, 0o600)
        link = d / "secrets" / "link.conf"
        link.symlink_to(p)
        with self.assertRaisesRegex(tw.Fail, "link"):
            tw.read_private(link, "wg0.conf")

    def test_auth_file_written_once_root_only_with_one_route(self):
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d, True)
        (d / "secrets").mkdir()
        out = io.StringIO()
        sys_stdout, sys.stdout = sys.stdout, out
        try:
            self.assertEqual(tw.main(["auth-file", "--stack", str(d)]), 0)
            self.assertEqual(tw.main(["auth-file", "--stack", str(d)]), 2)  # never replaced
        finally:
            sys.stdout = sys_stdout
        p = d / "secrets" / "gluetun-auth.toml"
        self.assertEqual(stat.S_IMODE(os.stat(p).st_mode), 0o600)
        text = p.read_text()
        key = tw.read_apikey(p)
        self.assertNotIn(key, out.getvalue())
        self.assertEqual(re.findall(r"^routes = .*$", text, re.M), ['routes = ["PUT /v1/vpn/settings"]'])
        self.assertEqual(text.count("[[roles]]"), 1)

    def test_events_scrub_keeps_times_and_drops_addresses_and_keys(self):
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d, True)
        e = tw.Events(d / "ev.jsonl", "A")
        rec = e.write(T0, "x", note=f"at 10:00:00.5 {ENDPOINT} 2001:db8::1 {PRIV} fine")
        self.assertEqual(rec["note"], "at 10:00:00.5 [redacted] [redacted] [redacted] fine")
        self.assertTrue(rec["redacted"])
        self.assertNotIn("redacted", e.write(T0, "y", ok="plain"))
        assert_clean(self, (d / "ev.jsonl").read_text())
        self.assertEqual(stat.S_IMODE(os.stat(d / "ev.jsonl").st_mode) & 0o022, 0)

    def test_preflight_refuses_userspace_wireguard_and_missing_wg(self):
        s = Sim(self)
        s.host.link = lambda pid: (5, "other")
        with self.assertRaisesRegex(tw.Fail, "kernel WireGuard") as e:
            s.w.preflight()
        self.assertEqual(e.exception.code, 3)
        s.host.has = lambda tool: tool != "wg"
        with self.assertRaisesRegex(tw.Fail, "wireguard-tools"):
            s.w.preflight()

    def test_preflight_refuses_a_gluetun_without_the_key(self):
        s = Sim(self)
        s.g.put = lambda key, body: (401, "")
        with self.assertRaisesRegex(tw.Fail, "LODESTAR_GLUETUN_AUTH"):
            s.w.preflight()

    def test_preflight_refuses_an_unlisted_server(self):
        s = Sim(self)
        s.pia.server_name = lambda ip: None
        with self.assertRaisesRegex(tw.Fail, "server list"):
            s.w.preflight()


# ------------------------------------------------------------------ the real PIA client, over TLS
def openssl(*args, cwd):
    subprocess.run(["openssl", *args], cwd=cwd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


class Certs:
    """A test CA shaped like PIA's (no keyUsage), a server cert with CN only (as PIA's
    are), one with a SAN for another name, and one from a different CA. The token and
    server-list hosts use public CAs, so the localhost cert comes from a CA that passes
    Python's strict checks."""

    def __init__(self, d):
        self.d = d
        for ca, ext in (("ca", []), ("other", []), ("webca", ["-addext", "keyUsage=critical,keyCertSign,cRLSign"])):
            openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", f"{ca}.key", "-out", f"{ca}.crt",
                    "-days", "2", "-subj", f"/CN=test {ca}", *ext, cwd=d)
        self.leaf("cn", f"/CN={CN}", None, "ca")
        self.leaf("san", f"/CN={CN}", "subjectAltName=DNS:someone.else", "ca")
        self.leaf("localhost", "/CN=localhost", "subjectAltName=DNS:localhost\nkeyUsage=critical,digitalSignature,"
                  "keyEncipherment\nextendedKeyUsage=serverAuth\nauthorityKeyIdentifier=keyid", "webca")
        self.leaf("foreign", f"/CN={CN}", None, "other")

    def leaf(self, name, subj, ext, ca):
        d = self.d
        openssl("req", "-newkey", "rsa:2048", "-nodes", "-keyout", f"{name}.key", "-out", f"{name}.csr", "-subj", subj,
                cwd=d)
        extra = []
        if ext:
            (d / f"{name}.ext").write_text(ext + "\n")
            extra = ["-extfile", f"{name}.ext"]
        openssl("x509", "-req", "-in", f"{name}.csr", "-CA", f"{ca}.crt", "-CAkey", f"{ca}.key", "-CAcreateserial",
                "-out", f"{name}.crt", "-days", "2", *extra, cwd=d)


class PIAHandler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_GET(self):
        srv = self.server
        srv.seen.append(self.path)
        if self.path.startswith("/addKey"):
            q = dict(p.split("=", 1) for p in self.path.split("?", 1)[1].split("&"))
            srv.queries.append(q)
            body = srv.addkey_reply(q)
        elif self.path.startswith("/servers"):
            body = json.dumps({"regions": [{"id": "ca_test", "servers": {"wg": [{"ip": ENDPOINT, "cn": CN.upper()}]}}]})
            body += "\nSIGNATURE\n"
        else:
            self.send_response(404)
            self.end_headers()
            return
        data = body.encode() if isinstance(body, str) else body
        self.send_response(srv.status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        n = int(self.headers.get("Content-Length", 0))
        form = self.rfile.read(n).decode()
        ok = f'name="username"\r\n\r\n{USER}\r\n' in form and f'name="password"\r\n\r\n{PASSWORD}\r\n' in form
        body = json.dumps({"status": "OK", "token": TOKEN} if ok else {"status": "ERROR"}).encode()
        self.send_response(200 if ok else 401)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def tls_server(certs, name, handler=PIAHandler):
    srv = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(certs.d / f"{name}.crt", certs.d / f"{name}.key")
    srv.socket = ctx.wrap_socket(srv.socket, server_side=True)
    srv.handle_error = lambda *a: None  # a client that stops reading (the size cap) is expected
    srv.seen, srv.queries, srv.status = [], [], 200
    srv.addkey_reply = lambda q: json.dumps({"status": "OK", "server_key": SERVER_KEY, "server_port": 1337,
                                             "server_ip": ENDPOINT, "server_vip": "10.0.0.1", "peer_ip": PEER_IP + "/32",
                                             "peer_pubkey": q["pubkey"]})
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv


@unittest.skipUnless(shutil.which("openssl"), "needs openssl")
class PIAClientTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.dir = Path(tempfile.mkdtemp())
        cls.certs = Certs(cls.dir)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.dir, True)

    def serve(self, name):
        srv = tls_server(self.certs, name)
        self.addCleanup(srv.shutdown)
        self.addCleanup(srv.server_close)
        return srv

    def pia(self, srv):
        port = srv.server_address[1]
        return tw.PIA(ca=self.certs.d / "ca.crt", addkey_port=port, token_url=f"https://localhost:{port}/token",
                      serverlist_url=f"https://localhost:{port}/servers", web_cafile=str(self.certs.d / "webca.crt"))

    def test_addkey_pinned_to_ip_name_and_ca_with_curls_cn_fallback(self):
        srv = self.serve("cn")
        r = self.pia(srv).addkey("127.0.0.1", CN, TOKEN, pub_of(PRIV))
        self.assertTrue(r.ok, r.code)
        self.assertEqual(r.fields, {"server_key": SERVER_KEY, "port": 1337, "peer_ip": PEER_IP, "server_ip": ENDPOINT,
                                    "gateway": "10.0.0.1"})
        q, = srv.queries
        self.assertEqual(q["pubkey"].replace("%2B", "+").replace("%2F", "/").replace("%3D", "="), pub_of(PRIV))

    def test_addkey_refuses_wrong_name_wrong_ca_and_a_san_for_another_name(self):
        srv = self.serve("cn")
        self.assertEqual(self.pia(srv).addkey("127.0.0.1", "other401", TOKEN, pub_of(PRIV)).code, "certificate_name")
        srv2 = self.serve("san")
        self.assertEqual(self.pia(srv2).addkey("127.0.0.1", CN, TOKEN, pub_of(PRIV)).code, "certificate_name")
        srv3 = self.serve("foreign")
        self.assertEqual(self.pia(srv3).addkey("127.0.0.1", CN, TOKEN, pub_of(PRIV)).code, "certificate")
        self.assertEqual(srv.queries + srv2.queries + srv3.queries, [])  # the token never went out

    def test_addkey_replies_mapped_to_codes(self):
        srv = self.serve("cn")
        pia = self.pia(srv)
        cases = [
            (json.dumps({"status": "ERROR", "message": "Login failed!"}), 200, (False, "refused", True, "ERROR")),
            (json.dumps({"status": "ERROR", "message": f"no {TOKEN}"}), 500, (False, "refused", False, "ERROR")),
            (json.dumps({"status": "OK", "server_key": "x", "server_port": 1, "peer_ip": PEER_IP}), 200,
             (False, "reply_fields", False, "OK")),
            (json.dumps({"status": "OK", "server_key": SERVER_KEY, "server_port": True, "peer_ip": PEER_IP}), 200,
             (False, "reply_fields", False, "OK")),
            ("not json", 200, (False, "reply_not_json", False, "")),
            ("x" * (tw.MAX_REPLY + 10), 200, (False, "reply_too_large", False, "")),
        ]
        for body, status, want in cases:
            srv.addkey_reply, srv.status = (lambda q, b=body: b), status
            r = pia.addkey("127.0.0.1", CN, TOKEN, pub_of(PRIV))
            self.assertEqual((r.ok, r.code, r.auth_refused, r.pia_status), want, body[:40])
            assert_clean(self, json.dumps(vars(r)))

    def test_pinned_context_accepts_pias_real_ca_shape(self):
        """PIA's CA (vm/pia-ca.rsa.4096.crt) has no keyUsage, like the test CA here: with
        Python 3.13's strict default, every chain it signs would be refused."""
        text = subprocess.run(["openssl", "x509", "-in", str(tw.PIA_CA), "-noout", "-text"], capture_output=True,
                              text=True, check=True).stdout
        self.assertNotIn("Key Usage", text)
        ctx = tw.pinned_context(tw.PIA_CA)
        self.assertEqual(ctx.verify_flags & getattr(ssl, "VERIFY_X509_STRICT", 0), 0)
        self.assertEqual(ctx.verify_mode, ssl.CERT_REQUIRED)
        self.assertEqual(len(ctx.get_ca_certs()), 1)  # PIA's CA, not the system store

    def test_addkey_no_server(self):
        s = socket.socket()
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
        s.close()
        r = tw.PIA(ca=self.certs.d / "ca.crt", addkey_port=port).addkey("127.0.0.1", CN, TOKEN, pub_of(PRIV))
        self.assertEqual(r.code, "no_reply")

    def test_token_and_server_name(self):
        srv = self.serve("localhost")
        pia = self.pia(srv)
        self.assertEqual(pia.token(USER, PASSWORD), TOKEN)
        self.assertIsNone(pia.token(USER, "wrong"))
        self.assertEqual(pia.server_name(ENDPOINT), CN)  # lowercased
        self.assertIsNone(pia.server_name("192.0.2.99"))


# ------------------------------------------------------------------ the real host commands, with stubs
NSENTER = r"""#!/usr/bin/env bash
case "$1" in --net=/proc/*/ns/net) shift ;; *) exit 9 ;; esac
exec "$@"
"""
DOCKER = r"""#!/usr/bin/env bash
[ "$1 $2" = "inspect --format" ] || exit 9
[ -e "$STUB/docker-down" ] && { echo "Cannot connect to the Docker daemon" >&2; exit 1; }
cat "$STUB/container" 2>/dev/null || { echo "Error: No such object: $4" >&2; exit 1; }
"""
IP = r"""#!/usr/bin/env bash
[ "$*" = "-d -o link show dev wg0" ] || exit 9
exec python3 -I "$STUB/model.py" ip
"""
WG = r"""#!/usr/bin/env bash
case "$*" in
  "show wg0 latest-handshakes") exec python3 -I "$STUB/model.py" hs ;;
  "show wg0 transfer") exec python3 -I "$STUB/model.py" transfer ;;
  genkey) python3 -I -c 'import base64,os;print(base64.b64encode(os.urandom(32)).decode())' ;;
  pubkey) python3 -I -c 'import base64,hashlib,sys;print(base64.b64encode(hashlib.sha256(("pub:"+sys.stdin.read().strip()).encode()).digest()).decode())' ;;
  *) exit 9 ;;
esac
"""
# wg0 as a function of time and a state file: alive, traffic flows both ways; dead, only out.
MODEL = r"""
import json, os, sys, time
st = json.load(open(os.path.join(os.environ["STUB"], "state.json")))
now = time.time()
what = sys.argv[1]
if what == "ip":
    print(f"{st['ifindex']}: wg0: <POINTOPOINT,NOARP,UP,LOWER_UP> mtu 1420 \\    link/none \\    wireguard addrgenmode none")
elif what == "hs":
    print(f"PEERKEY\t{st['hs']}")
else:
    rx = st["rx0"] + (int((now - st["since"]) * 1000) if st["alive"] else st["rx_frozen"])
    tx = st["rx0"] + int((now - st["since"]) * 1000)
    print(f"PEERKEY\t{rx}\t{tx}")
"""


class StubHost(tw.Host):
    def __init__(self, stub):
        self.stub = stub

    def env_extra(self):
        return {"PATH": f"{self.stub}:{tw.base_env()['PATH']}", "STUB": str(self.stub)}

    def has(self, tool):
        return True


class ControlHandler(BaseHTTPRequestHandler):
    """gluetun's control server: PUT /v1/vpn/settings with the role's key."""

    def log_message(self, *a):
        pass

    def do_PUT(self):
        srv = self.server
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))) or b"{}")
        if self.path != "/v1/vpn/settings" or self.headers.get("X-API-Key") != "k" * 43:
            code, text = 401, "Unauthorized\n"
        elif not body:
            code, text = 200, "settings left unchanged"
        else:
            srv.puts.append(body)
            srv.on_put(body)
            code, text = (400, f"bad {ENDPOINT}") if srv.reject else (200, "running")
        data = text.encode()
        self.send_response(code)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class LiveRig:
    """The stubs, the state file, a local PIA over TLS and a fake control server."""

    def __init__(self, test, certs, refuse_current=False):
        self.test = test
        self.stack = stack_dir(test)
        self.stub = self.stack / "stub"
        self.stub.mkdir()
        for name, text in (("nsenter", NSENTER), ("docker", DOCKER), ("ip", IP), ("wg", WG)):
            (self.stub / name).write_text(text)
            os.chmod(self.stub / name, 0o755)
        (self.stub / "model.py").write_text(MODEL)
        (self.stub / "container").write_text("true false 4242\n")
        self.state = {"ifindex": 5, "hs": int(time.time()) - 20, "rx0": 1000, "since": time.time(), "alive": True,
                      "rx_frozen": 0}
        self.lock = threading.Lock()
        self.save()
        self.registered = {pub_of(PRIV)}
        self.refuse_current = refuse_current
        self.pia_srv = tls_server(certs, "cn")
        self.pia_srv.addkey_reply = self.addkey
        test.addCleanup(self.pia_srv.shutdown)
        test.addCleanup(self.pia_srv.server_close)
        self.ctl = ThreadingHTTPServer(("127.0.0.1", 0), ControlHandler)
        self.ctl.puts, self.ctl.reject, self.ctl.on_put = [], False, self.on_put
        threading.Thread(target=self.ctl.serve_forever, daemon=True).start()
        test.addCleanup(self.ctl.shutdown)
        test.addCleanup(self.ctl.server_close)
        self.pia = tw.PIA(ca=certs.d / "ca.crt", addkey_port=self.pia_srv.server_address[1])
        self.pia.server_name = lambda ip: CN if ip == ENDPOINT else None
        self.pia.token = lambda u, p: TOKEN if (u, p) == (USER, PASSWORD) else None
        real = self.pia.addkey  # the arm's server is a documentation address: the local fake stands in
        self.pia.addkey = lambda ip, cn, tok, pub: real("127.0.0.1", cn, tok, pub) if ip == ENDPOINT else None

    def save(self):
        tmp = self.stub / "state.tmp"
        tmp.write_text(json.dumps(self.state))
        os.replace(tmp, self.stub / "state.json")

    def drop(self):
        with self.lock:
            now = time.time()
            self.state.update(rx_frozen=int((now - self.state["since"]) * 1000), alive=False)
            self.registered.discard(pub_of(PRIV))
            self.save()

    def revive(self):
        now = time.time()
        self.state.update(ifindex=self.state["ifindex"] + 1, hs=int(now), rx0=0, since=now, alive=True)
        self.save()

    def addkey(self, q):
        pub = q["pubkey"].replace("%2B", "+").replace("%2F", "/").replace("%3D", "=")
        if q["pt"] != TOKEN or (self.refuse_current and pub == pub_of(PRIV)):
            return json.dumps({"status": "ERROR", "message": "nope"})
        with self.lock:
            fresh = pub not in self.registered
            self.registered.add(pub)
            if fresh and pub == pub_of(PRIV):
                self.revive()  # the same key and answer: gluetun's own retries handshake again
        return json.dumps({"status": "OK", "server_key": SERVER_KEY, "server_port": 1337, "server_ip": ENDPOINT,
                           "peer_ip": PEER_IP})

    def on_put(self, body):
        with self.lock:
            if pub_of(body["wireguard"]["private_key"]) in self.registered:
                self.revive()

    def watcher(self, events="ev.jsonl"):
        args = types.SimpleNamespace(arm="A", stack=str(self.stack), container=None,
                                     login=str(self.stack / "login.json"), token=None,
                                     events=str(self.stack / events))
        return tw.make_watcher(args, StubHost(self.stub), self.pia, io.StringIO())

    def records(self, events="ev.jsonl"):
        p = self.stack / events
        text = p.read_text() if p.exists() else ""
        assert_clean(self.test, text)
        return [json.loads(line) for line in text.splitlines()]


def wait_for(cond, deadline_s=60):
    end = time.monotonic() + deadline_s
    while time.monotonic() < end:
        if cond():
            return True
        time.sleep(0.2)  # polling a condition, with a deadline
    return False


@unittest.skipUnless(shutil.which("openssl") and sys.platform.startswith("linux"), "needs openssl and Linux")
class LiveTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.dir = Path(tempfile.mkdtemp())
        cls.certs = Certs(cls.dir)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.dir, True)

    def setUp(self):
        self._port = tw.CONTROL_PORT

    def tearDown(self):
        tw.CONTROL_PORT = self._port

    def test_host_commands_through_the_stubs(self):
        rig = LiveRig(self, self.certs)
        h = StubHost(rig.stub)
        self.assertEqual(h.container("gluetun-a"), (4242, False))
        self.assertEqual(h.link(4242), (5, "wireguard"))
        priv = h.genkey()
        self.assertRegex(priv, tw.WGKEY.pattern)
        self.assertEqual(h.pubkey(priv), pub_of(priv))
        w = rig.watcher()
        r = w.read_wg(4242)
        self.assertEqual(r[0], 5)
        (rig.stub / "container").write_text("false false 0\n")
        self.assertIsNone(h.container("gluetun-a"))  # stopped
        (rig.stub / "container").unlink()
        self.assertIsNone(h.container("gluetun-a"))  # removed: "No such object"
        (rig.stub / "docker-down").write_text("")
        self.assertEqual(h.container("gluetun-a"), "error")  # Docker didn't answer: not a stopped gluetun

    def test_control_put_child_over_the_namespace_loopback(self):
        rig = LiveRig(self, self.certs)
        tw.CONTROL_PORT = rig.ctl.server_address[1]
        h = StubHost(rig.stub)
        self.assertEqual(h.control_put(4242, "k" * 43, {}), (200, "settings left unchanged"))
        self.assertEqual(h.control_put(4242, "wrong" * 9, {}), (401, ""))
        rig.ctl.reject = True
        body = {"wireguard": {"private_key": PRIV, "addresses": [f"{PEER_IP}/32"]}}
        st, outcome = h.control_put(4242, "k" * 43, body)
        self.assertEqual((st, outcome), (400, ""))  # an error body is never read out
        self.assertEqual(rig.ctl.puts, [body])

    def _restore(self, refuse_current):
        rig = LiveRig(self, self.certs, refuse_current=refuse_current)
        tw.CONTROL_PORT = rig.ctl.server_address[1]
        w = rig.watcher()
        w.preflight()
        w.start_state(time.time())
        t = threading.Thread(target=w.run, daemon=True)
        t.start()
        self.addCleanup(t.join, 30)
        self.addCleanup(setattr, w, "stop", True)
        self.assertTrue(wait_for(lambda: any(r["kind"] == "hour" for r in rig.records()) or w.hour["reads"] >= 2))
        dropped = time.time()
        rig.drop()
        self.assertTrue(wait_for(lambda: any(r["kind"] == "restored" for r in rig.records())), rig.records())
        took = time.time() - dropped
        w.stop = True
        t.join(30)
        r = next(x for x in rig.records() if x["kind"] == "restored")
        return rig, r, took

    def test_real_time_restore_same_key(self):
        rig, r, took = self._restore(refuse_current=False)
        self.assertLess(r["outage_s"], 30)  # end to end with the shipped thresholds: under 3 probes
        self.assertLess(took, 45)  # loose: a loaded runner is slower than the record says
        self.assertTrue(r["within_restore_s"])
        self.assertEqual(rig.ctl.puts, [])
        print(f"\n  same key: restored {took:.1f} s after the drop (outage_s {r['outage_s']})", file=sys.stderr)

    def test_real_time_restore_new_key_through_the_control_server(self):
        rig, r, took = self._restore(refuse_current=True)
        self.assertLess(r["outage_s"], 30)
        self.assertLess(took, 45)
        self.assertTrue(r["within_restore_s"])
        put, = rig.ctl.puts
        self.assertNotEqual(put["wireguard"]["private_key"], PRIV)
        conf = tw.parse_conf((rig.stack / "secrets" / "wg0.conf").read_text())
        self.assertEqual(conf["priv"], put["wireguard"]["private_key"])
        print(f"\n  new key: restored {took:.1f} s after the drop (outage_s {r['outage_s']})", file=sys.stderr)

    def test_a_kept_name_failing_pias_certificate_fails_closed_over_tls(self):
        """addKey pins PIA's CA and the name whichever way the name came: a kept name the
        server's certificate doesn't carry is refused before the token goes out."""
        rig = LiveRig(self, self.certs)
        tw.CONTROL_PORT = rig.ctl.server_address[1]
        kept = rig.stack / "secrets" / tw.CN_FILE
        tw.write_kept_cn(kept, "k" * 43, ENDPOINT, "other401")
        w = rig.watcher()
        w.preflight()
        self.assertEqual((w.cn, w.cn_source), ("other401", "kept"))
        r = w.register(w.live, PRIV, pub_of(PRIV))
        self.assertEqual((r.ok, r.code), (False, "certificate_name"))
        self.assertEqual(rig.pia_srv.queries, [])  # the token never went out
        self.assertFalse(kept.exists())
        w2 = rig.watcher()
        w2.preflight()  # looked up again, and the server's own name passes
        self.assertEqual((w2.cn, w2.cn_source), (CN, "list"))
        self.assertTrue(w2.register(w2.live, PRIV, pub_of(PRIV)).ok)

    def test_check_command_and_its_output(self):
        rig = LiveRig(self, self.certs)
        tw.CONTROL_PORT = rig.ctl.server_address[1]
        args = types.SimpleNamespace(arm="A", stack=str(rig.stack), container=None,
                                     login=str(rig.stack / "login.json"), token=None)
        out = io.StringIO()
        sys_stdout, sys.stdout = sys.stdout, out
        try:
            self.assertEqual(tw.cmd_check(args, StubHost(rig.stub), rig.pia), 0)
        finally:
            sys.stdout = sys_stdout
        self.assertIn("OK: arm A", out.getvalue())
        assert_clean(self, out.getvalue())


if __name__ == "__main__":
    unittest.main()
