#!/usr/bin/env python3
"""The verdict on a crawler qualification run (G-cr-qual): PASS, FAIL or NO VERDICT.

  python3 -I verdict.py REPORT_DIR --out NEW_DIR [--diagnosed lodestar|outside]

Every rule was fixed before the run: docs/decisions/2026-12-22-X-cr-qual-sheet.md. The rates,
the latency split and the memory fit are analyze_cr.py's; this file adds the run's own
evidence (the leak tests, the watch, the build and the exit) and the order of judgement:

  1. Lodestar itself failed                 FAIL
  2. the run is invalid                     NO VERDICT (its figures are shown, not judged)
  3. a measured line is missed              FAIL
  4. a line couldn't be measured            NO VERDICT
  5. otherwise                              PASS

A qualification run goes on for 12 h after its 24 h window (X-cr-balanced-rate). The rate and
the latency are judged on the 24 h alone; the memory slope on hours 12 to 36, because twelve
hours can't tell 1.55 from 2.0. The slope over hours 12 to 24 is reported beside it. If
fewer than 70 a minute are stored in the 12 h, a slope under the limit isn't measured; one over it
is still a miss. The checks on
pauses, the preset and the switches cover all 36 hours. A run
without the 12 h (an older one, or the candidate's) is judged on hours 12 to 24 as before.

The release candidate's run (an entry called G-v1-crawl-<n>) is judged by the same rules and
lines. It runs as shipped: no crawler setting may come from outside, and the preset and the
switches it shows must be those of the qualification that passed, which qual.json names.

A run also ends at the first hour mark that shows its rate can't pass any more (X-qual-fail-early,
EARLY_STOPS below). It's judged on its closed hours by the same rules and in the same order: the
line it was stopped for is missed, and what a part of the window can't show is "not measured".

REPORT_DIR holds:
  qual.json         {schema: 1, kind: "cr_qual_run", entry_id, preset, commit, image_id,
                    tools_commit, notice_version, fresh_folder, written_utc}, written by qual.sh
  run/              collect.py's evidence, a round-mode comb run (PLACEMENT below)
  watch.json        {schema: 1, entry_id, watched_from, watched_to, stop, vpn_ok, host_ok, hung_before_stop, pauses: [{utc,
                    seconds}]}, written whole and then renamed: the first thing that stopped the run (STOPS below, or null), whether the VPN and the
                    host were healthy then (true, false, or null for unknown), whether
                    Lodestar had already hung before it, and every VPN pause. After an early
                    stop for the rate also `hours`: how many closed hours it was judged on
  end.json          {schema: 1, entry_id, process_identity, stopped_utc, exit_code, oom_killed, leak_logs: {name:
                    sha256}}, written by qual.sh after the last leak test: how Lodestar's process
                    ended, and which leak-test logs are this run's
  leak1.log, leak2.log, and leak2-retest.log if there was one: leak-test.sh's output
  host.jsonl        host_samples.py's 10 s samples (recorded, never judged)

`--diagnosed` is the runner's finding on a failure whose cause the evidence leaves unclear. It
changes nothing else.

The report is aggregates only. Every text in it comes from a fixed list in this file or from
the analyzer's own check names, and a report that holds anything else isn't written.

Exit: 0 PASS, 3 FAIL, 4 NO VERDICT, 5 withheld. 1 is a fault in this tool and 2 a wrong command
line, so neither is ever read as a verdict. Python 3.12+, standard library only.
"""

import argparse
from datetime import datetime, timedelta, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import re
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import analyze_cr  # noqa: E402
import analyze_cr0  # noqa: E402

collect = analyze_cr.collect
PASS, FAIL, NO_VERDICT = "PASS", "FAIL", "NO VERDICT"
EXIT = {PASS: 0, FAIL: 3, NO_VERDICT: 4}
WITHHELD = 5

# The lines (owner-decisions §2.123, §2.115), read from the analyzer so there's one copy.
MEAN_MIN, HOUR_MIN = analyze_cr.GATE_MEAN, analyze_cr.GATE_HOUR
SLOPE_MAX = analyze_cr0.MEMORY_FIT["bar_mib_per_hour"]
MIN_SAMPLES = analyze_cr.THIN_SAMPLES  # a latency regime with fewer isn't exercised

# The rate can end a run early (owner, 2026-12-28: "Take a fail early mentality").
WINDOW_HOURS = analyze_cr.collect.SPEC_HOURS["comb"]
# The mean is judged from this hour mark on. A quarter of the window is then over, and with it the
# start of a new library, whose hours say least about the rest.
MEAN_FROM_HOUR = 6
# It counts as lost once the hours left would have to average more than this many times the best hour
# so far. In the one 24 h crawl whose hours are in the repository (CR-0), they swung from 9 to 16 a
# minute, and the 18 after the sixth averaged 0.91 of the best of the first six. A quarter above
# the best leaves room for a run that is still speeding up.
MEAN_ROOM = 1.25
EARLY_STOPS = {
    "rate_hour_low": f"an hour was under {HOUR_MIN:g} a minute",
    "rate_mean_lost": f"the 24 h mean can't reach {MEAN_MIN:g} a minute any more",
}

# A VPN pause (nothing received, the same interface) is allowed up to this long (owner, §2.103's
# R2), and this many in any one hour.
PAUSE_MAX_SECONDS, PAUSES_PER_HOUR = 30, 3

# collect.py's round-mode placement for this run, and the switches it must find in effect:
# round 1's candidate set (CR-SPEC-round1 §2).
PLACEMENT = {"round": 2, "attempt": "cr-qual", "day": 1}
ARM = {"balanced": "B", "aggressive": "A"}
SWITCHES = {s: s != "route_backoff" for s in analyze_cr.ROUND_SWITCHES}

# What watch.py may record as the stop. These name their own cause, outside Lodestar.
CAUSE_STOPS = {
    "vpn_silent": "nothing came back through the VPN for over 30 s",
    "vpn_pauses": "more than three VPN pauses in one hour",
    "vpn_interface_replaced": "the VPN reconnected",
    "gluetun_restarted": "the VPN container restarted",
    "gluetun_unhealthy": "the VPN container turned unhealthy",
    "exit_changed": "the VPN exit changed",
    "host_rebooted": "the machine restarted",
    "docker_restarted": "Docker restarted",
    "disk_low": "the disk ran short",
}
# These are only symptoms: a crash or a hang looks like one from the watch, so they void the
# run without saying why, and Lodestar's own failure is still looked for.
SYMPTOM_STOPS = {
    "scrape_failed": "a reading failed",
    "scrape_gap": "readings were too far apart",
    "collector_lost": "the collector stopped",
    "watch_error": "the watch itself failed",
    "backstop": "the time limit stopped the run",
    "stopped_by_hand": "someone stopped the run",
}
# Stopped on purpose: tearing the stack down can itself look like a hang.
DELIBERATE_STOPS = {"backstop", "stopped_by_hand"}
OUTSIDE_STOPS = {**CAUSE_STOPS, **SYMPTOM_STOPS}
LODESTAR_STOPS = {
    "lodestar_exited": "Lodestar exited",
    "lodestar_restarted": "Lodestar restarted",
    "lodestar_hung": "Lodestar stopped answering",
}
STOPS = {**OUTSIDE_STOPS, **LODESTAR_STOPS, **EARLY_STOPS}

# collect.py's end reasons that are Lodestar's own failure when nothing outside caused them.
COLLECTOR_FAILURES = {
    "three_consecutive_health_failures": "lodestar_hung",
    "three_consecutive_metrics_failures": "lodestar_hung",
    "active_peer_requests_without_completion_for_five_minutes": "lodestar_hung",
    "three_consecutive_capacity_violations": "design_bound_broken",
    "process_memory_over_1GiB_for_five_samples": "memory_over_1gib",
    "rss_over_1GiB_for_five_samples": "memory_over_1gib",
    "process_exited_instance_restarted": "lodestar_restarted",
    # The container was started again or replaced. It never restarts by itself (restart: "no").
    "process_exited_identity_changed": "lodestar_restarted",
}
# Reasons that don't show whose doing it was: a container someone restarted, and the collector's
# fallback on the working set, page cache included, when it can't read Lodestar's own memory.
UNCLEAR_REASONS = {"process_exited_identity_changed", "rss_over_1GiB_for_five_samples"}
FAILURES = {**LODESTAR_STOPS,
            "design_bound_broken": "Lodestar went over one of its own design bounds",
            "memory_over_1gib": "Lodestar held over 1 GiB for five readings",
            "network_taken": "the network Lodestar shares was taken away"}
# Exit codes that say something outside asked the process to stop, or killed it. Docker gives 255
# to a container that was running when Docker or the machine died.
KILLED_FROM_OUTSIDE = {0, 137, 143, 255}
# Lodestar's own code for "my network was taken away" (crates/lodestar/src/net_watch.rs): gluetun
# stopped or was replaced, whatever anything else recorded.
NETWORK_TAKEN = 75
# Notes of these on the machine, near the end, leave the cause of a failure open.
OUTAGES = {"link_outage", "router_outage", "public_ip_change", "power_event", "host_reboot"}
FIRST_TORRENTS_MAX = 1000  # in the first count, which comes within minutes of the start

# leak-test.sh's failures when the handshake never completed and nothing leaked.
HANDSHAKE = "wireguard_handshake_never_completed"
HANDSHAKE_ONLY = {HANDSHAKE, "leak_test", "flow_alive_down", "flow_alive_ifdown", "vpn_interface_held_down"}
# Its failures that say the test couldn't run or the tunnel wasn't up, not that anything leaked.
# Any other failed name, one this file doesn't know included, is read as a leak check. So is
# tunnel_recovers: it also fails when traffic comes back by another address than the first exit.
NOT_A_LEAK = re.compile(
    r"tool_missing_[a-z0-9_]+|probe_(ran|image|tools)|capture_ready_[a-z]+|tunnel_(started|healthy|back_after_stop)"
    r"|gluetun_(started|stopped|resumed)|(tcp_literal|dns|ping)_up|vpn_interface(_live|_down)?|flow_started|veth_found|container_mac"
    r"|egress_found|host_egress_found|args_valid|block_(running|check)|wg_conf_present|endpoint_valid"
    r"|compose_installed|stop_window_exercised")

INVALID = {
    **OUTSIDE_STOPS,
    "run_record_unusable": "the run's own record is missing or malformed",
    "watch_record_unusable": "the watch's record is missing or malformed",
    "evidence_unreadable": "the collector's evidence can't be read",
    "evidence_unforeseen": "the evidence has a shape this tool doesn't expect, so none of it was judged",
    "window_incomplete": "the run didn't reach its full length",
    "rehearsal": "this was a rehearsal",
    "folder_not_fresh": "the data folder wasn't empty at the start",
    "end_record_unusable": "the record of how the run ended is missing or malformed",
    "records_dont_match": "the records aren't all of one run",
    "vpn_container_changed": "the VPN container changed, stopped or wasn't recorded during the run",
    "exit_code_unknown": "how Lodestar's process ended isn't known",
    "settings_from_outside": "a crawler setting was given from outside, so the candidate didn't run as shipped",
    "settings_not_confirmed": "the evidence doesn't show the settings under test were in effect",
    "store_not_shown_fresh": "the first count of torrents is missing, or too high for a new library",
    "other_version": "its lookup slots or its question rate aren't what these tools know for its preset: judge it "
                     "with the tools of its commit",
    "wrong_image": "another image ran",
    "wrong_commit": "another commit ran",
    "first_leak_test_not_passed": "the first leak test didn't pass",
    "second_leak_test_not_passed": "the second leak test didn't pass",
    "exit_not_checked": "the VPN exit wasn't read at every hour",
    "exit_is_the_uplink": "traffic left by the machine's own connection",
    "segment_invalid": "the analyzer found the evidence incomplete",
    "segment_void": "a setting under test wasn't in effect",
    "cause_unclear": "Lodestar failed and the cause isn't clear",
    "cause_outside": "Lodestar failed because of something outside it",
    "early_stop_not_shown": "it was stopped early for its rate, but the evidence doesn't show that the rate couldn't pass",
}
FINDINGS = {
    "leak_check_failed_first": "security: a leak check failed in the first leak test",
    "leak_check_failed_second": "security: a leak check failed in the second leak test",
    "exit_is_the_uplink": "security: traffic left by the machine's own connection",
}
# The run wasn't of the candidate, so not even a crash counts against it.
NOT_THE_CANDIDATE = {"other_version", "run_record_unusable", "records_dont_match", "wrong_image", "wrong_commit", "rehearsal",
                     "segment_void", "settings_not_confirmed", "settings_from_outside"}
# Each of these must be there and ok before anything counts for or against the candidate.
SETTINGS_SHOWN = {"declared_preset", "declared_switches", "safe_restart_on"}
SETTINGS_CHECKS = {"declared_preset", "declared_switches", "safe_restart_on", "preset_stayed_declared",
                   "switches_stayed_declared"}
NOTES = {
    "second_leak_test_passed_on_retest": "the second leak test's handshake failed once, and its retest passed in full",
    "first_reading_after_first_torrents": "torrents were stored before the first reading; the folder was "
                                          "checked empty before the start",
    "first_reading_late": "the first count of torrents came late; the folder was checked empty before the start",
    "killed_after_the_window": "Lodestar ran until the crawl ended but didn't stop in time and was killed",
    "ended_by_the_signal": "Lodestar ended on the stop signal without a clean exit",
    "network_counts_missing": "the collector couldn't read the network's byte counts, so a silent VPN shows only in the watch",
    "health_checks_failed": "Lodestar failed some of its health checks",
    "diagnosis_not_used": "a diagnosis was given, but the evidence was already clear",
    "slow_after_the_window": "fewer than 70 torrents a minute were stored in hours 24 to 36, so the crawl was too slow to "
                             "show that memory holds: a slope under the limit doesn't count as met",
    "host_samples_incomplete": "the machine's CPU and disk samples cover under 98 % of the window",
}
NEXT = {
    "promote_balanced": "CR-COMB makes the Balanced preset with these switches the default",
    "promote_aggressive": "CR-COMB makes the Aggressive preset with these switches the default",
    "gates_met": "the runner records it for G-v1-crawler and G-v1-soak-linux",
    "new_candidate": "a fix, then a new release candidate and a fresh run",
    "runner_confirms": "the runner looks at why Lodestar had to be killed, before this result counts",
    "runner_decides": "the runner decides: a line that a recommendation needs wasn't measured",
    "aggressive_24h": "recommended: Aggressive, alone, for 24 h, as a new entry once the owner has agreed",
    "runner_memory": "the runner chooses between a longer run and a fix; Aggressive isn't run",
    "fix_then_qualify": "a fix, then a fresh qualification; Aggressive isn't run",
    "owner_choice": "the owner chooses, with both presets' figures",
    "new_entry": "a new entry from the runner, and a new VPN login if the connection is lost; nothing is retried by itself",
    "own_tools": "judge this run again with the tools of its commit; if these are its tools, the runner looks into it",
    "new_run": "a new entry from the runner; nothing is retried by itself",
    "runner_diagnosis": "the runner diagnoses the cause; until then there's no verdict",
}
LINES = {
    "mean": "24 h mean, new searchable torrents a minute",
    "worst_hour": "lowest hour, new searchable torrents a minute",
    "p50_backlog": "p50 discovery to searchable, in a backlog",
    "p95_clear": "p95 discovery to searchable, without a backlog",
    "memory_slope": "memory slope over hours 12 to {}, upper bound, MiB an hour",
}
SHORT = {"p50_backlog": "p50 line", "p95_clear": "p95 line"}


def number(value):
    """A finite number. An integer too long for a float is none, and never an exception."""
    try:
        return analyze_cr.number(value)
    except OverflowError:
        return False


# ----------------------------------------------------------------- the run's own evidence
# What a passing leak test has to show, whatever its last line says: these checks ok, and these
# counts there and zero.
LEAK_SHOWN = {f"{name}_{phase}" for name in ("no_egress_captured", "no_host_egress") for phase in ("down", "ifdown")} | {
    "no_host_icmp_to_endpoint"}
LEAK_ZERO = {f"{name}_{phase}" for name in ("captured_packets", "host_egress_packets") for phase in ("down", "ifdown")} | {
    "host_icmp_to_endpoint"}


def read_json(path):
    """The object in `path`, or None: a missing or malformed file is missing evidence."""
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError, RecursionError):
        return None
    return value if isinstance(value, dict) else None


def read_text(path):
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, ValueError):
        return None


def utc(text):
    try:
        t = datetime.fromisoformat(str(text).replace("Z", "+00:00"))
    except ValueError:
        return None
    return t if t.tzinfo is not None else None


def known_format(doc):
    return type(doc.get("schema")) is int and doc["schema"] == 1  # `true` is no format number


CANDIDATE = "G-v1-"


def switches_known(value):
    return isinstance(value, dict) and set(value) == set(collect.SWITCH_ENV) and all(isinstance(v, bool) for v in value.values())


def qualified(report):
    """What the qualification in the folder `report` had in effect, or None unless it passed:
    {commit, entry_id, preset, switches}, the switches as the running process showed them."""
    said, qual, run = (read_json(Path(report) / name) for name in ("verdict/verdict.json", "qual.json", "run/run.json"))
    qual = check_qual(qual)
    switches = ((run or {}).get("config") or {}).get("effective_switches")
    if (said is None or qual is None or qual["entry_id"].startswith(CANDIDATE) or said.get("verdict") != PASS
            or said.get("next") not in (f"promote_{qual['preset']}", "runner_confirms") or not switches_known(switches)
            or any(said.get(k) != qual[k] for k in ("entry_id", "commit", "image_id", "preset"))
            or run.get("commit") != qual["commit"] or switches != {**SWITCHES, "safe_restart": True}):
        return None
    return {"commit": qual["commit"], "entry_id": qual["entry_id"], "preset": qual["preset"], "switches": switches}


def check_qualified(doc):
    """The candidate's `qualified` field is whole; for a qualification run there must be none."""
    had = doc.get("qualified")
    if not str(doc.get("entry_id")).startswith(CANDIDATE):
        return "qualified" not in doc
    return (isinstance(had, dict) and had.get("preset") == doc.get("preset") and switches_known(had.get("switches"))
            and QUALIFICATION.fullmatch(str(had.get("entry_id"))) is not None
            and re.fullmatch(r"[0-9a-f]{40}", str(had.get("commit"))) is not None)


def check_qual(doc):
    """qual.json, or None when any field isn't exactly what qual.sh writes."""
    if (doc is None or not known_format(doc) or doc.get("kind") != "cr_qual_run"
            or KEYED["entry_id"].fullmatch(str(doc.get("entry_id"))) is None
            or re.fullmatch(r"[0-9a-f]{40}", str(doc.get("tools_commit"))) is None
            or type(doc.get("notice_version")) is not int or not 0 < doc["notice_version"] < 1000
            or not isinstance(doc.get("preset"), str) or doc["preset"] not in ARM
            or re.fullmatch(r"[0-9a-f]{40}", str(doc.get("commit"))) is None
            or re.fullmatch(r"sha256:[0-9a-f]{64}", str(doc.get("image_id"))) is None
            or utc(doc.get("written_utc")) is None or not isinstance(doc.get("fresh_folder"), bool)
            or not check_qualified(doc)):
        return None
    return doc


def check_watch(doc):
    """watch.json with its pauses parsed, or None. An unknown stop is unusable, never ignored."""
    if doc is None or not known_format(doc) or "stop" not in doc or not isinstance(doc.get("hung_before_stop"), bool):
        return None
    stop, pauses = doc["stop"], doc.get("pauses")
    since, until = utc(doc.get("watched_from")), utc(doc.get("watched_to"))
    if since is None or until is None or until < since or KEYED["entry_id"].fullmatch(str(doc.get("entry_id"))) is None:
        return None
    if stop is not None and (not isinstance(stop, str) or stop not in STOPS):
        return None
    if any(k not in doc or not (doc[k] is None or isinstance(doc[k], bool)) for k in ("vpn_ok", "host_ok")):
        return None
    if not isinstance(pauses, list):
        return None
    out = []
    for p in pauses:
        t = utc(p.get("utc")) if isinstance(p, dict) else None
        if t is None or not number(p.get("seconds")) or not 0 <= p["seconds"] <= 1e6:
            return None
        if not since <= t <= until:
            return None  # a pause nobody was watching
        out.append((t, p["seconds"]))
    hours = doc.get("hours")
    if (type(hours) is not int or not 1 <= hours <= WINDOW_HOURS) if stop in EARLY_STOPS else hours is not None:
        return None
    if stop is None and (doc["hung_before_stop"] or not (doc["vpn_ok"] is True and doc["host_ok"] is True)):
        return None  # nothing stopped it, yet something wasn't known to be healthy: contradictory
    return {"stop": stop, "vpn_ok": doc["vpn_ok"], "host_ok": doc["host_ok"], "pauses": sorted(out),
            "hung_before_stop": doc["hung_before_stop"], "entry_id": doc["entry_id"], "from": since, "to": until,
            "hours": hours}


def check_end(doc):
    """end.json with its time parsed, or None."""
    if doc is None or not known_format(doc) or KEYED["entry_id"].fullmatch(str(doc.get("entry_id"))) is None:
        return None
    code, logs, stopped = doc.get("exit_code"), doc.get("leak_logs"), utc(doc.get("stopped_utc"))
    if stopped is None or "exit_code" not in doc or not (code is None or type(code) is int) \
            or not isinstance(doc.get("oom_killed"), bool) or not isinstance(logs, dict) \
            or not isinstance(doc.get("process_identity"), str if code is not None else (str, type(None))) \
            or not all(k in LEAK_LOGS.values() and isinstance(v, str) for k, v in logs.items()):
        return None
    return {"entry_id": doc["entry_id"], "stopped": stopped, "exit_code": code, "oom_killed": doc["oom_killed"],
            "leak_logs": logs, "process_identity": doc.get("process_identity")}


def pause_stop(pauses):
    """The rule on VPN pauses, checked again here: the longest, then the most in any hour."""
    if any(s > PAUSE_MAX_SECONDS for _, s in pauses):
        return "vpn_silent"
    for i in range(len(pauses) - PAUSES_PER_HOUR):
        if pauses[i + PAUSES_PER_HOUR][0] - pauses[i][0] < timedelta(hours=1):
            return "vpn_pauses"
    return None


def leak_state(text):
    """`pass`, `handshake` (the tunnel never came up, and no leak check failed), `leak` (a
    leak check failed), `not_run` (the test couldn't do its work), or `missing` (no log, or one that never reached its verdict)."""
    lines = [l.strip() for l in (text or "").splitlines() if l.strip()]
    if not lines:
        return "missing"
    failed = {l.split(None, 1)[1] for l in lines if l.startswith("fail ")}
    counts = [l.split()[1:3] for l in lines if re.fullmatch(r"count [a-z0-9_]+ [0-9]+", l)]
    if any(name in LEAK_ZERO and n.strip("0") for name, n in counts):  # whatever a later line says
        return "leak"
    if not failed:
        shown = {l.split(None, 1)[1] for l in lines if l.startswith("ok ")}
        whole = LEAK_SHOWN <= shown and LEAK_ZERO <= {name for name, _ in counts} and not any(l.startswith("skip") for l in lines)
        return "missing" if lines[-1] != "ok leak_test" else "pass" if whole else "not_run"
    if HANDSHAKE in failed and failed <= HANDSHAKE_ONLY:
        return "handshake"
    if failed != {"leak_test"} and all(f == "leak_test" or f in HANDSHAKE_ONLY or NOT_A_LEAK.fullmatch(f) for f in failed):
        return "not_run"
    return "leak"


def exit_code(result, end):
    """How the process ended, as the collector saw it or else as qual.sh read it after the stop;
    None when neither knows. Two different codes are one too many: None again."""
    shutdown = (result or {}).get("shutdown")
    seen = {c for c in (shutdown.get("exit_code") if isinstance(shutdown, dict) else None, (end or {}).get("exit_code"))
            if type(c) is int}
    return seen.pop() if len(seen) == 1 else None


def lodestar_failure(result, watch, last_anon, vpn_trouble=False, end=None, outage=False):
    """(failure code, cause) when Lodestar itself failed, else (None, None). The cause is
    `lodestar`, `outside` or `unclear`: Lodestar's only when the evidence says so by itself (an
    exit code of its own, a hang, a broken bound) and the VPN and the host are both known to have
    been healthy. `vpn_trouble`: the evidence itself shows the VPN wasn't. `outage`: someone noted
    one on the machine near the end."""
    reason = str((result or {}).get("reason") or "")
    word = (watch or {}).get("stop")
    code, oom = exit_code(result, end), True in ((result or {}).get("oom_killed"), (end or {}).get("oom_killed"))
    own = code is not None and code not in KILLED_FROM_OUTSIDE
    finished = reason == "baseline_window_complete"
    failure, clear = COLLECTOR_FAILURES.get(reason), reason not in UNCLEAR_REASONS
    if watch is not None and watch["hung_before_stop"]:
        failure = failure or "lodestar_hung"
    elif word in DELIBERATE_STOPS or word in EARLY_STOPS:
        clear = False  # a code of its own, below, still says which came first
    if code == NETWORK_TAKEN:
        return "network_taken", "outside"
    if own:  # it ended by itself, whatever the collector or the watch stopped for
        failure, clear = failure or "lodestar_exited", True
    elif oom:
        # Killed for memory: its own doing only if it held over 1 GiB; else the host ran short.
        failure, clear = failure or "lodestar_exited", number(last_anon) and last_anon > 2 ** 30
    elif failure is None and (word in LODESTAR_STOPS or reason.startswith("process_exited") and word not in CAUSE_STOPS):
        # The watch's word, or a process stopped or killed from outside. Only a hang shows itself.
        failure = word if word in LODESTAR_STOPS else "lodestar_exited"
        clear = failure == "lodestar_hung"
    if failure is None:
        return None, None
    if finished and not own and not oom:
        clear = False  # a whole window of good readings contradicts it
    if outage:
        clear = False
    healthy = [False if vpn_trouble else None if watch is None else watch["vpn_ok"],
               None if watch is None else watch["host_ok"]]
    if word in CAUSE_STOPS or False in healthy:  # that came first, or was there too
        return failure, "outside"
    return failure, "lodestar" if clear and None not in healthy else "unclear"


def vpn_container_ok(run, result, rows):
    """One gluetun, running, as the network parent in every row the collector wrote."""
    changes = (result or {}).get("network_parent_changes", 0)
    seen = {r["row"].get("network_parent_identity") for r in rows}
    return ((run.get("network") or {}).get("gluetun_network_parent") is True and type(changes) is int and changes == 0
            and len(seen) == 1 and all(isinstance(x, str) and x for x in seen)
            and all(r["row"].get("network_parent_running") is True for r in rows))


def received_nothing(rows):
    """Whether two readings in a row show no byte received. The count adds the container's own
    network to the tunnel's, and the readings themselves raise it, so a rise proves nothing."""
    seen = [n.get("rx_bytes") for n in (r["row"].get("net") for r in rows) if isinstance(n, dict)]
    return any(number(a) and number(b) and b <= a for a, b in zip(seen, seen[1:]))


def outage_noted(run_dir, rows):
    """An outage someone noted in the last 10 minutes of the readings, or after them, by UTC: the
    elapsed time starts again when the machine does. One noted after a restart, or without a
    time, always counts."""
    def near(a):
        t = utc(a.get("time"))
        return a.get("same_boot") is not True or t is None or not rows or t >= rows[-1]["utc"] - timedelta(minutes=10)
    return any(a.get("category") in OUTAGES and near(a) for a in analyze_cr.load_activity(run_dir))


def settings_as_declared(run, preset):
    """What the collector was told and saw beside the switches: the preset it took its own limits
    from, and no crawler variable it doesn't know."""
    return ((run.get("settings") or {}).get("intensity") == preset
            and not (run.get("config") or {}).get("unknown_switch_env"))


SLOTS_UNSET = 2  # readings at most: the second comes a minute after the first


def slots_seen(rows):
    """The slots gauge's readings from when the DHT's node had set it. It reads 0 until then: the node
    first looks its routers up by name, and without an answer that takes it 5 s (crates/dht/src/node/
    actor.rs, `LOOKUP_TIMEOUT`), so the first reading can come before it. No version has 0 slots. Any
    later 0 still counts, and so do readings that are all 0."""
    seen = [v for r in rows if r["snap"] and (v := analyze_cr.get(r["snap"], analyze_cr.LEDGER["cap"])) is not None]
    began = next((i for i, v in enumerate(seen) if v != 0), len(seen))
    return seen[began:] if began <= min(SLOTS_UNSET, len(seen) - 1) else seen


def other_version(run, rows, preset, segment):
    """The run's own numbers when they're another version's, else None: a slots gauge that isn't the
    preset's here, or an interval that asked more than the preset does here. The gauge is read from every
    row, so it shows for a run that was cut short too. Another preset in effect explains both, and
    has its own check."""
    if ((run.get("config") or {}).get("settings_api") or {}).get("intensity") not in (None, preset):
        return None
    on = ((run.get("config") or {}).get("effective_switches") or {}).get("preset_slots")
    want = analyze_cr.PRESET_SLOTS[preset] if on is True else collect.BASE_SLOTS
    seen = set(slots_seen(rows)) if isinstance(on, bool) else set()
    # Only an interval that really asked more: the analyzer's other count has the unread ones too.
    over = (((segment or {}).get("bundle") or {}).get("caps") or {}).get("intervals_measured_over_rate") or 0
    if not seen - {want} and not over:
        return None
    return {"slots": sorted(v for v in seen if number(v) and abs(v) < 1e9)[:5], "slots_expected": want,
            "intervals_over_rate": over}


def as_shipped(run):
    """Whether nothing outside set the preset or a switch: every one is the program's default."""
    config = run.get("config") or {}
    return (config.get("env_preset") == "unset" and isinstance(config.get("switch_env"), dict)
            and set(config["switch_env"]) == set(collect.SWITCH_ENV) and set(config["switch_env"].values()) == {"unset"})


def mismatched(evidence, rows):
    """Whether the records can't all be of one run: the entry's id, the process, the times, the
    number of readings and the leak logs' hashes have to agree. A record that's missing or
    malformed is its own reason, not this one."""
    qual, run, result, watch, end = (evidence[k] for k in ("qual", "run", "result", "watch", "end"))
    started, first, last = utc(run.get("started")), rows[0]["utc"], rows[-1]["utc"]
    near = timedelta(minutes=10)
    if started is None or not timedelta(0) <= started - utc(qual["written_utc"]) <= timedelta(hours=2) \
            or not timedelta(0) <= first - started <= near:
        return True
    process = run.get("process_identity")
    if not isinstance(process, str) or any(r["row"].get("process_identity") != process for r in rows):
        return True
    if result is not None:
        ended = utc(result.get("ended"))
        if result.get("process_identity") != process or result.get("samples") != len(rows) or ended is None \
                or not timedelta(0) <= ended - last <= near:
            return True
    if watch is not None and (watch["entry_id"] != qual["entry_id"] or abs(watch["from"] - started) > near
                              or watch["stop"] is None and watch["to"] < last):
        return True
    if end is not None:
        whole = (result or {}).get("reason") == "baseline_window_complete"
        ended = utc((result or {}).get("ended")) or last
        if (end["entry_id"] != qual["entry_id"] or end["process_identity"] not in (None, process)
                or not last - (timedelta(0) if whole else near) <= end["stopped"] <= ended + timedelta(minutes=15)
                or watch is not None and end["stopped"] < watch["from"]):
            return True
        found = {LEAK_LOGS[k]: hashlib.sha256(evidence[k].encode()).hexdigest() for k in LEAK_LOGS if evidence[k] is not None}
        if found != end["leak_logs"]:
            return True
    return False


def exit_problems(rows, uplink):
    """The exit's salted hash: one value through the run, read within 90 s of every hour
    boundary with the machine's own address beside it, and never an address the machine is known
    to have had (`uplink` is the launch's). An exit or an address that was read is never set
    aside. A look without the `uplink` field isn't this collector's evidence, so the exit counts
    as not checked; a failed read is recorded as one, and costs only its own look."""
    looks, recorded = analyze_cr.exit_looks(rows)
    uplink = uplink if isinstance(uplink, str) and uplink else None
    bounds = [r["utc"] for r in rows if r["row"].get("boundary")]
    late = timedelta(seconds=analyze_cr.BOUNDARY_LATE)
    out = set()
    if not (recorded and uplink and bounds) or not all(
            any(t is not None and exit_ and own and timedelta(0) <= t - b <= late for t, exit_, own in looks) for b in bounds):
        out.add("exit_not_checked")
    if len({exit_ for _, exit_, _ in looks if exit_}) > 1:
        out.add("exit_changed")
    if analyze_cr.exit_is_the_uplink(looks, uplink):
        out.add("exit_is_the_uplink")
    return sorted(out)


def arm_entry(preset, digest, switches=None):
    """The declaration entry analyze_cr.py judges the arm against. Its own declaration schema
    needs round 1's 8 vCPUs, comparator and registry digest, so it's built here; the image is
    checked by id in `invalid_reasons`, and `digest` only restates what Docker reported."""
    return {**PLACEMENT, "arm": ARM[preset], "role": "candidate", "preset": preset, "switches": dict(SWITCHES) if switches is None else {k: v for k, v in switches.items() if k != "safe_restart"},
            "exit": "X", "image_digest": digest}


def host_figures(text, start, end, cpus):
    """CPU and disk over the window, from host_samples.py's lines. Recorded, never judged."""
    if text is None or start is None or end is None:
        return None
    rows, seen = [], set()
    for line in text.splitlines():
        try:
            s = json.loads(line)
        except (ValueError, RecursionError):
            continue
        t = utc(s.get("utc")) if isinstance(s, dict) else None
        if t is not None and start <= t < end and t not in seen:
            seen.add(t)
            rows.append((t, s))
    slots = math.ceil((end - start).total_seconds() / 10)
    rank = analyze_cr.nearest_rank

    def series(name, picked=rows):
        return [s[name] for _, s in picked if number(s.get(name))]
    cpu, steal, disk = series("cpu"), series("steal"), series("disk_write_ms")
    hours = []
    for h in range(24):
        lo = start + timedelta(hours=h)
        part = series("cpu", [(t, s) for t, s in rows if lo <= t < lo + timedelta(hours=1)])
        hours.append(round(rank(part, 0.95), 4) if part else None)
    return {"coverage": round(len(cpu) / slots, 4) if slots else 0.0, "logical_cpus": cpus,
            "cpu_p95": rank(cpu, 0.95), "cpu_mean": round(sum(cpu) / len(cpu), 4) if cpu else None,
            "steal_p95": rank(steal, 0.95), "disk_write_p99_ms": rank(disk, 0.99), "cpu_p95_by_hour": hours}


# ----------------------------------------------------------------- the lines
def line(status, value=None, limit=None, **more):
    return {"status": status, "value": value, "limit": limit, **more}


def at_least(value, limit):
    if not number(value):
        return line("not_measured", None, limit)
    return line("met" if value >= limit else "missed", value, limit)


def latency_line(block, name):
    share, bound = (analyze_cr.CLEAR_SHARE, analyze_cr.CLEAR_SECONDS) if name == "clear" else (
        analyze_cr.BACKLOG_SHARE, analyze_cr.BACKLOG_SECONDS)
    reg = (block or {}).get(name)
    if not isinstance(reg, dict):  # not judged as a whole: series absent, or a data fault
        return line("not_measured", None, bound, samples=None)
    more = {"samples": reg.get("samples"), "dropped": reg.get("dropped_delta"), "coverage": reg.get("coverage"), "share": share}
    value = reg.get("quantile_seconds")
    if value == "+Inf":
        value, more["over_every_bucket"] = None, True
    if number(reg.get("samples")) and reg["samples"] < MIN_SAMPLES:
        return line("not_exercised", value, bound, **more)
    status = {"pass": "met", "fail": "missed"}.get(reg.get("verdict"), "not_measured")
    return line(status, value, bound, **more)


def memory_line(fit):
    """The upper bound of the slope's 95 % interval against 2.0 MiB/h. A miss says whether the
    interval straddles the line or lies clearly over it."""
    fit = fit if isinstance(fit, dict) else {}
    ci = fit.get("ci95_mib_per_hour")
    ok = isinstance(ci, list) and len(ci) == 2 and all(number(x) for x in ci)
    if fit.get("refused") or fit.get("window_complete") is not True or not ok:
        return line("not_measured", None, SLOPE_MAX)
    more = {"slope": fit.get("slope_mib_per_hour"), "lower_bound": ci[0]}
    if ci[1] <= SLOPE_MAX:
        return line("met", ci[1], SLOPE_MAX, **more)
    return line("missed", ci[1], SLOPE_MAX, label="straddles" if ci[0] <= SLOPE_MAX else "clearly_over", **more)


def memory_context(segment, zero_memory=False):
    """What memory did beside its line, never judged: the slope over hours 12 to 24 when the line
    is read from a longer one, and the growth for each 1,000 stored torrents."""
    tail = "memory_with_tail" in segment
    window = memory_line(None if zero_memory else segment.get("memory")) if tail else {}
    grown, after = segment.get("memory_growth") or {}, segment.get("tail") or {}
    use = grown.get("available") is True and not zero_memory
    return {"hours_to": 24 + analyze_cr.collect.TAIL_HOURS if tail else 24,
            "hours_12_to_24": {"slope": window.get("slope"), "lower_bound": window.get("lower_bound"), "upper_bound": window["value"]} if tail else None,
            "after_24": {"stored_per_min": after.get("stored_per_min"), "lowest_hour": min(after.get("hourly_stored_per_min") or [None])} if tail else None,
            "mib_per_1000_stored": grown.get("mib_per_1000_stored") if use else None,
            "mib_per_1000_stored_ci95": grown.get("mib_per_1000_stored_ci95") if use else None,
            "stored_per_hour": grown.get("stored_per_hour") if use else None,
            "slope_from_time_alone": grown.get("time_only_slope_mib_per_hour") if use else None}


def slow_tail(segment):
    """Whether the crawl stalled after its window (the runner, 2026-12-28): under the hourly floor,
    over the tail as a whole, or not known. It only ever makes a pass milder. One slow hour is only shown."""
    if "memory_with_tail" not in segment:
        return False
    stored = (segment.get("tail") or {}).get("stored_per_min")
    return not number(stored) or stored < HOUR_MIN


def judge_lines(segment, zero_memory=False):
    num = segment.get("numerator") or {}
    hours = [h.get("net_per_min") for h in num.get("hourly") or []]
    whole = len(hours) == 24 and all(number(h) for h in hours)
    regimes = segment.get("latency_regimes")
    out = {"mean": at_least((num.get("window") or {}).get("mean_net_per_min"), MEAN_MIN),
           "worst_hour": at_least(min(hours) if whole else None, HOUR_MIN),
           "p50_backlog": latency_line(regimes, "backlog"), "p95_clear": latency_line(regimes, "clear"),
           "memory_slope": memory_line(None if zero_memory else segment.get("memory_with_tail", segment.get("memory")))}
    if slow_tail(segment) and out["memory_slope"]["status"] == "met":
        out["memory_slope"]["status"] = "not_measured"  # its figures stay; a miss stays a miss
    out["worst_hour"]["hours_under"] = sum(h < HOUR_MIN for h in hours) if whole else None
    if out["p50_backlog"]["status"] == out["p95_clear"]["status"] == "not_exercised":
        for name in ("p50_backlog", "p95_clear"):  # nothing says how fast torrents became searchable
            out[name]["status"] = "not_measured"
    return out


def hourly_rates(segment):
    return [h.get("net_per_min") for h in (segment.get("numerator") or {}).get("hourly") or []]


def mean_needed(rates, mean):
    """What the hours left would have to average for the window's mean to reach its limit."""
    left = WINDOW_HOURS - len(rates)
    return (MEAN_MIN * WINDOW_HOURS - mean * len(rates)) / left if left else None


def early_stop(segment):
    """Which of EARLY_STOPS the closed hours in `segment` show, or None: the rate can still pass, or
    it isn't known. The figures and the limits are the ones the lines are judged by. At the window's
    own end nothing is left to expect, so the mean itself decides."""
    rates, mean = hourly_rates(segment), ((segment.get("numerator") or {}).get("window") or {}).get("mean_net_per_min")
    if not rates or len(rates) > WINDOW_HOURS or not all(number(r) for r in [*rates, mean]):
        return None
    if at_least(min(rates), HOUR_MIN)["status"] == "missed":
        return "rate_hour_low"
    if len(rates) == WINDOW_HOURS:
        return "rate_mean_lost" if at_least(mean, MEAN_MIN)["status"] == "missed" else None
    if len(rates) >= MEAN_FROM_HOUR and mean_needed(rates, mean) > MEAN_ROOM * max(rates):
        return "rate_mean_lost"
    return None


def early_lines(segment, why):
    """The lines of a run stopped early: the one it was stopped for is missed, and the rest of what
    needs the whole window isn't measured. After all 24 hours only the memory line is open."""
    lines, rates = judge_lines(segment), hourly_rates(segment)
    if len(rates) == WINDOW_HOURS:
        return lines
    mean = segment["numerator"]["window"]["mean_net_per_min"]
    lines["mean"] = line("missed" if why == "rate_mean_lost" else "not_measured", mean, MEAN_MIN)
    lines["worst_hour"] = line("missed" if why == "rate_hour_low" else "not_measured", min(rates), HOUR_MIN,
                               hours_under=sum(r < HOUR_MIN for r in rates))
    for name in SHORT:
        lines[name] = line("not_measured", None, lines[name]["limit"], samples=None)
    return lines


# ----------------------------------------------------------------- the verdict
def decide(failed, invalid, lines):
    """The order of judgement, and nothing else."""
    statuses = [l["status"] for l in lines.values()] if lines else ["not_measured"]
    if failed:
        return FAIL, 1
    if invalid:
        return NO_VERDICT, 2
    if "missed" in statuses:
        return FAIL, 3
    if "not_measured" in statuses:
        return NO_VERDICT, 4
    return PASS, 5


def next_step(verdict, preset, failed, invalid, lines, candidate=False):
    if candidate and verdict != NO_VERDICT:
        return "gates_met" if verdict == PASS else "new_candidate"
    if verdict == PASS:
        return f"promote_{preset}"
    if verdict == NO_VERDICT and "other_version" in invalid:
        return "own_tools"
    if verdict == NO_VERDICT:
        # A candidate's run keeps the VPN connection, so another needs no login.
        return "runner_diagnosis" if "cause_unclear" in invalid else "new_run" if candidate else "new_entry"
    if preset == "aggressive":
        return "owner_choice"
    if failed:
        return "fix_then_qualify"
    missed = {k for k, l in lines.items() if l["status"] == "missed"}
    if "memory_slope" in missed:  # the runner's: a memory miss never starts an Aggressive run
        return "runner_memory"
    if not missed <= {"mean", "worst_hour"}:  # more crawling wouldn't fix it
        return "fix_then_qualify"
    # Aggressive could only help a run that is sound but slow, and known to be sound.
    return "runner_decides" if "not_measured" in {l["status"] for l in lines.values()} else "aggressive_24h"


def early_words(hours, why):
    return f"stopped early after hour {hours} of {WINDOW_HOURS} because {EARLY_STOPS[why]}"


def headline(verdict, lines, leaks, killed=False, uplink=False, early=None):
    """The first line: the verdict, an early stop with its hour and reason, a line that wasn't
    exercised, and a leak test that failed or gave no result, so its silence is never read as "no
    leak". `leaks` is (name, state) pairs."""
    more = [early_words(*early)] if early else []
    more += [f"{SHORT[k]} not exercised" for k in SHORT if verdict == PASS and lines[k]["status"] == "not_exercised"]
    more += [f"the {name} leak test " + ("found a leak" if state == "leak" else "didn't run in full")
             for name, state in leaks if state != "pass"]
    more += ["traffic left by the machine's own connection"] if uplink else []
    more += ["didn't stop in time, was killed"] if killed else []
    return ", ".join([verdict] + more)


def judge(evidence, diagnosed=None):
    """The report, from `load`'s evidence."""
    qual, watch, result = evidence["qual"], evidence["watch"], evidence["result"]
    segment, end = evidence["segment"], evidence["end"]
    invalid, findings, notes = set(), set(), set()
    if evidence["unforeseen"]:
        invalid.add("evidence_unforeseen")
    if qual is None:
        invalid.add("run_record_unusable")
    else:
        if qual["fresh_folder"] is not True:
            invalid.add("folder_not_fresh")
        run = evidence["run"] or {}
        if run.get("sha256_kind") != "image_id" or "sha256:" + str(run.get("sha256")) != qual["image_id"]:
            invalid.add("wrong_image")
        if run.get("commit") != qual["commit"]:
            invalid.add("wrong_commit")

    first, second, retest = (leak_state(evidence[k]) for k in ("leak1", "leak2", "leak2_retest"))
    if first != "pass":
        invalid.add("first_leak_test_not_passed")
    if first == "leak":
        findings.add("leak_check_failed_first")
    if second == "handshake" and retest == "pass":
        notes.add("second_leak_test_passed_on_retest")
    elif second != "pass":
        invalid.add("second_leak_test_not_passed")
    if "leak" in (second, retest):
        findings.add("leak_check_failed_second")
        invalid.add("second_leak_test_not_passed")

    final = "leak" if "leak" in (second, retest) else "pass" if second == "handshake" and retest == "pass" else second
    leaks = [("first", first)] + ([("second", final)] if first == "pass" else [])

    if watch is None:
        invalid.add("watch_record_unusable")
    else:
        if watch["stop"] in OUTSIDE_STOPS:
            invalid.add(watch["stop"])
        paused = pause_stop(watch["pauses"])
        if paused:
            invalid.add(paused)

    if evidence["vpn_container"] is False:
        invalid.add("vpn_container_changed")
    if evidence["mismatched"]:
        invalid.add("records_dont_match")
    if end is None:
        invalid.add("end_record_unusable")
    if evidence["received_nothing"]:
        invalid.add("vpn_silent")
    if evidence["other_version"]:
        invalid.add("other_version")
    candidate = qual is not None and qual["entry_id"].startswith(CANDIDATE)
    if candidate and not as_shipped(evidence["run"] or {}):
        invalid.add("settings_from_outside")
    if evidence["settings_as_declared"] is False:
        invalid.add("settings_not_confirmed")
    trouble = evidence["received_nothing"] or bool(watch and pause_stop(watch["pauses"])) or evidence["vpn_container"] is False or bool(
        {"exit_changed", "exit_is_the_uplink"} & set(evidence["exit"]))
    failure, cause = lodestar_failure(result, watch, evidence["last_anon"], trouble, end, evidence["outage_noted"])
    settled = cause
    if diagnosed is not None:
        if cause == "unclear":
            settled = diagnosed
        else:
            notes.add("diagnosis_not_used")
    if failure and settled != "lodestar":
        invalid.add("cause_unclear" if settled == "unclear" else "cause_outside")

    if result is not None and result.get("finalization_complete") is not True:
        invalid.add("evidence_unreadable")  # the collector couldn't write all of its end
    if result is None:
        invalid.add("collector_lost")
    elif result.get("reason") != "baseline_window_complete" and not failure and \
            not (watch and watch["stop"]):
        invalid.add("window_incomplete")
    early = (watch["hours"], watch["stop"]) if watch and watch["stop"] in EARLY_STOPS else None
    if early and (segment is None or len(hourly_rates(segment)) != early[0] or early_stop(segment) != early[1]):
        invalid.add("early_stop_not_shown")  # the watch's word alone is never a miss
        early = None
    # A run stopped early was ended in good order too, so how Lodestar stopped is read the same way.
    finished, code = early is not None or (result or {}).get("reason") == "baseline_window_complete", exit_code(result, end)
    if finished and code is None:
        invalid.add("exit_code_unknown")
    killed = finished and code == 137 and not failure
    if killed:
        notes.add("killed_after_the_window")
    elif finished and code == 143 and not failure:
        notes.add("ended_by_the_signal")
    failed_checks = []
    if segment is None:
        invalid |= {"evidence_unreadable", "settings_not_confirmed"}
    else:
        if segment.get("rehearsal") is not False:
            invalid.add("rehearsal")
        if segment.get("window_hours") != (early[0] if early else WINDOW_HOURS) or "numerator" not in segment:
            invalid.add("window_incomplete")
        failed_checks = sorted({c["check"] for c in segment.get("checks") or []
                                if not c["ok"] and c["effect"] in ("invalid", "missing", "void")})
        if SETTINGS_CHECKS & set(failed_checks):
            invalid.add("segment_void")
        if not SETTINGS_SHOWN <= {c["check"] for c in segment.get("checks") or [] if c["ok"]}:
            invalid.add("settings_not_confirmed")
        if any(not c["ok"] and c["effect"] == "not_measured" for c in segment.get("checks") or []):
            notes.add("first_reading_late")
        # However late it came: a big old library takes longest to count.
        fresh = number(evidence["first_torrents"]) and 0 <= evidence["first_torrents"] <= FIRST_TORRENTS_MAX
        if not fresh:
            invalid.add("store_not_shown_fresh")
        if failed_checks == ["fresh_store_at_start"] and qual is not None and qual["fresh_folder"] is True and fresh:
            # qual.sh saw the folder empty before the start, which is the stronger evidence. The
            # check only says the first torrents beat the first reading.
            notes.add("first_reading_after_first_torrents")
            failed_checks = []
        elif segment.get("verdict") != "valid":
            invalid.add("segment_void" if segment.get("verdict") == "void" else "segment_invalid")
    for problem in evidence["exit"]:
        invalid.add(problem)
        if problem in FINDINGS:
            findings.add(problem)

    lines = None
    if segment is not None and "numerator" in segment:
        lines = early_lines(segment, early[1]) if early else judge_lines(segment, evidence["zero_memory"])
    failed = failure if settled == "lodestar" and not invalid & NOT_THE_CANDIDATE else None
    verdict, step = decide(failed, invalid, lines)
    preset = qual["preset"] if qual else None
    host = evidence["host"]
    if host is None or host["coverage"] < 0.98:
        notes.add("host_samples_incomplete")
    if evidence["network_counts"] is False:
        notes.add("network_counts_missing")
    health = evidence["health"]
    if health and health["failed"]:
        notes.add("health_checks_failed")
    following = next_step(verdict, preset, failed, invalid, lines, candidate)
    if killed and verdict == PASS:
        following = "runner_confirms"
    if lines and slow_tail(segment) and number((segment.get("tail") or {}).get("stored_per_min")):
        notes.add("slow_after_the_window")
    if lines and step < 3:  # nothing here was judged, so nothing here reads as met or missed
        for l in lines.values():
            l.pop("label", None)
            l["status"] = "not_judged"
    timeline = (segment or {}).get("timeline") or {}
    peak = ((segment or {}).get("resources") or {}).get("peak_private_bytes")
    cores = ((segment or {}).get("resources") or {}).get("cpu_cores_mean")
    return {
        "schema": 1, "kind": "cr_qual_verdict", "headline": headline(verdict, lines, leaks, killed, "exit_is_the_uplink" in findings, early), "verdict": verdict,
        "judged_at_step": step, "preset": preset,
        **{k: qual[k] if qual else None for k in ("entry_id", "commit", "image_id", "tools_commit", "notice_version")},
        "window_start_utc": timeline.get("window_start_utc"), "window_end_utc": timeline.get("window_end_utc"),
        "lines_judged": step >= 3, "lines": lines,
        "memory_context": memory_context(segment, evidence["zero_memory"]) if lines else None,
        "hourly_net_per_min": hourly_rates(segment) if lines else None,
        "stopped_early": {"after_hour": early[0], "why": early[1], "mean_so_far": segment["numerator"]["window"]["mean_net_per_min"],
                          "needed_after": mean_needed(hourly_rates(segment), segment["numerator"]["window"]["mean_net_per_min"]),
                          "best_hour": max(hourly_rates(segment))} if early else None,
        "lodestar_failure": {"what": failure, "cause": cause, "diagnosed": diagnosed if settled != cause else None}
        if failure else None,
        "invalid": sorted(invalid), "failed_checks": failed_checks,
        "other_version": evidence["other_version"],
        "security_findings": sorted(findings), "notes": sorted(notes),
        "next": following, "exit_code": code, "health_checks": health,
        "vpn_pauses": {"count": len(watch["pauses"]), "longest_seconds": max((s for _, s in watch["pauses"]), default=0)}
        if watch else None,
        "leak_tests": {"first": first, "second": second, "second_retest": retest},
        "resources": {"host": host, "lodestar_cpu_cores_mean": cores,
                      "lodestar_peak_private_mib": round(peak / 2 ** 20, 1) if number(peak) else None},
    }


# ----------------------------------------------------------------- what may leave the machine
TIME = re.compile(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{1,6})?Z")
CHECK = re.compile(r"[A-Za-z0-9_]{1,64}")
QUALIFICATION = re.compile(r"G-cr-qual-[0-9]{1,3}")
KEYED = {"entry_id": re.compile(r"G-(cr-qual|v1-crawl)-[0-9]{1,3}"),
         "commit": re.compile(r"[0-9a-f]{40}"), "tools_commit": re.compile(r"[0-9a-f]{40}"), "image_id": re.compile(r"sha256:[0-9a-f]{64}"),
         "window_start_utc": TIME, "window_end_utc": TIME}
WORDS = (set(EXIT) | set(ARM) | set(INVALID) | set(FINDINGS) | set(NOTES) | set(NEXT) | set(FAILURES) | set(EARLY_STOPS)
         | {"cr_qual_verdict", "met", "missed", "not_measured", "not_exercised", "not_judged", "straddles", "clearly_over",
            "lodestar", "outside", "unclear", "pass", "handshake", "leak", "not_run", "missing"})
HEADLINE = (set(EXIT) | {f"{s} not exercised" for s in SHORT.values()}
            | {f"the {n} leak test {what}" for n in ("first", "second") for what in ("found a leak", "didn't run in full")}
            | {early_words(h, why) for h in range(1, WINDOW_HOURS + 1) for why in EARLY_STOPS}
            | {"didn't stop in time", "was killed", "traffic left by the machine's own connection"})
KNOWN_CHECKS = None


def known_checks():
    """The analyzer's own check names, read from its source: the only names `failed_checks` may
    carry, so text from the evidence can't pass for one."""
    global KNOWN_CHECKS
    if KNOWN_CHECKS is None:
        source = Path(analyze_cr.__file__).read_text(encoding="utf-8")
        KNOWN_CHECKS = set(re.findall(r'checks\.add\(\s*"[^"]*",\s*"([a-z0-9_]+)"', source))
        KNOWN_CHECKS |= set(re.findall(r'"((?:preset|switches)_stayed_[a-z]+)"', source))
        KNOWN_CHECKS |= {f"{s}_evidence" for s in SWITCHES}
    return KNOWN_CHECKS


def problems(value, key=None):
    """Where a report holds a text that isn't from a fixed list, or a number long enough to
    carry something: by key only, never the text itself."""
    if isinstance(value, dict):
        return [p for k, v in value.items() for p in problems(v, k)]
    if isinstance(value, list):
        return [p for v in value for p in problems(v, key)]
    if isinstance(value, str):
        if key in KEYED:
            return [] if KEYED[key].fullmatch(value) else [key]
        if key == "headline":
            return [] if set(value.split(", ")) <= HEADLINE else [key]
        if key == "failed_checks":
            return [] if value in known_checks() else [key]
        return [] if value in WORDS else [key]
    if isinstance(value, bool) or value is None:
        return []
    return [] if number(value) and abs(value) < 1e9 else [key]


# ----------------------------------------------------------------- reading a run
LEAK_LOGS = {"leak1": "leak1.log", "leak2": "leak2.log", "leak2_retest": "leak2-retest.log"}


def nothing():
    """The evidence of a run nothing can be read of."""
    return {**dict.fromkeys(("qual", "run", "result", "watch", "leak1", "leak2", "leak2_retest", "segment", "last_anon",
                             "host", "end", "vpn_container", "health", "settings_as_declared", "first_torrents", "network_counts")), "unforeseen": False,
            "received_nothing": False, "outage_noted": False, "mismatched": False, "zero_memory": False, "other_version": None, "exit": ["exit_not_checked"]}


def analyzed(run_dir, qual, run, hours=None):
    """analyze_cr.py's report on the run. With `hours`, on its first closed hours alone: the same
    code on a copy of the evidence that ends the window there, so the part and the whole can't
    differ in an hour's figure, in which readings count, or in what makes them unusable. The
    memory fits come out: they need the hours that aren't there."""
    declared = {"arms": [arm_entry(qual["preset"], run.get("image_digest"), (qual.get("qualified") or {}).get("switches"))]}
    if hours is None:
        return analyze_cr.analyze_segment(run_dir, None, declared)
    settings = run["settings"]
    _, hour_s, warm = analyze_cr.window_params("comb", settings)
    # The analyzer takes another window length only from a rehearsal. Whether it was one is put back below.
    cut = {**{k: v for k, v in settings.items() if k != "tail_hours"}, "rehearsal": True, "baseline_hours": hours,
           "hour_seconds": hour_s, "warmup_minutes": warm / 60}
    with tempfile.TemporaryDirectory() as folder:
        part = Path(folder)
        (part / "run.json").write_text(json.dumps({**run, "settings": cut}), encoding="utf-8")
        (part / "result.json").write_text(json.dumps(read_json(run_dir / "result.json") or {}), encoding="utf-8")
        for name in ("samples.jsonl", "activity.jsonl"):
            if (run_dir / name).exists():
                (part / name).write_bytes((run_dir / name).read_bytes())
        (part / "metrics").symlink_to((run_dir / "metrics").resolve())
        segment = analyze_cr.analyze_segment(part, None, declared)
    segment["rehearsal"] = settings.get("rehearsal") is True
    for name in ("memory", "memory_growth"):
        segment.pop(name, None)
    if analyze_cr.tail_hours(settings):
        segment["memory_with_tail"] = None  # the line is still the one over hours 12 to 36
    return segment


def so_far(root, hours):
    """For the watch, while the run goes on: the first `hours` closed hours' rates, their mean, and
    which of EARLY_STOPS they show. `unsure` names the analyzer's checks that fail so far; with any
    of them nothing may be decided. The one on the first torrents is left out, as in `judge`.
    `unread` are those among them that say readings are missing or unusable, not that a switch
    showed no effect."""
    root = Path(root)
    qual, run = check_qual(read_json(root / "qual.json")), read_json(root / "run/run.json")
    segment = analyzed(root / "run", qual, run, hours)
    failed = [c for c in segment.get("checks") or [] if not c["ok"] and c["check"] != "fresh_store_at_start"]
    stop = early_stop(segment)
    if hours >= WINDOW_HOURS and not analyze_cr.tail_hours(run["settings"]):
        stop = None  # the run is over anyway, and ends as a whole one
    mean = ((segment.get("numerator") or {}).get("window") or {}).get("mean_net_per_min")
    return {"hours": hours, "rates": hourly_rates(segment), "mean": mean, "stop": stop,
            "unsure": sorted({c["check"] for c in failed}), "unread": sorted({c["check"] for c in failed if c["effect"] != "void"})}


def load(root):
    """Everything `judge` reads. Evidence that can't be read is None, never a guess."""
    root = Path(root)
    run_dir = root / "run"
    qual, run = check_qual(read_json(root / "qual.json")), read_json(run_dir / "run.json")
    result = read_json(run_dir / "result.json")
    out = {**nothing(), **{k: read_text(root / name) for k, name in LEAK_LOGS.items()}, "qual": qual, "run": run,
           "result": result, "watch": check_watch(read_json(root / "watch.json")),
           "end": check_end(read_json(root / "end.json"))}
    if qual is None or run is None:
        return out
    try:
        rows = analyze_cr.load_rows(run_dir, "comb")
        anon = [r["row"].get("private_bytes") for r in rows if number(r["row"].get("private_bytes"))]
        out["last_anon"] = anon[-1] if anon else None
        out["zero_memory"] = any(a == 0 for a in anon)  # no process holds nothing: the reading failed
        out["vpn_container"] = vpn_container_ok(run, result, rows)
        out["received_nothing"], out["outage_noted"] = received_nothing(rows), outage_noted(run_dir, rows)
        out["network_counts"] = any(isinstance(r["row"].get("net"), dict) for r in rows)
        out["settings_as_declared"] = settings_as_declared(run, qual["preset"])
        out["first_torrents"] = next((r["values"]["torrents"] for r in rows if number(r["values"].get("torrents"))), None)
        out["mismatched"] = not rows or mismatched(out, rows)
        failed = sum(r["row"].get("health") != 200 for r in rows)
        out["health"] = {"readings": len(rows), "failed": failed, "share": failed / len(rows)} if rows else None
        out["exit"] = exit_problems(rows, (run.get("network_identity") or {}).get("uplink_hash"))
        out["segment"] = analyzed(run_dir, qual, run, (out["watch"] or {}).get("hours"))
    except Exception:  # noqa: BLE001: malformed evidence of any shape is unreadable, never a verdict
        out["segment"] = None
        return out
    finally:  # a segment that can't be read leaves the slots, which can
        try:
            out["other_version"] = other_version(run, rows, qual["preset"], out["segment"])
        except Exception:  # noqa: BLE001: unreadable, and `segment` says so already
            pass
    timeline = out["segment"].get("timeline") or {}
    try:
        out["host"] = host_figures(read_text(root / "host.jsonl"), utc(timeline.get("window_start_utc")),
                                   utc(timeline.get("window_end_utc")),
                                   run.get("logical_cpus") if number(run.get("logical_cpus")) else None)
    except Exception:  # noqa: BLE001: recorded, never judged, so it can't cost the verdict
        out["host"] = None
    return out


def judge_folder(root, diagnosed=None):
    """The report on a folder. Evidence of a shape nothing above foresaw is unreadable, so it
    gives NO VERDICT, never a crash a caller could take for one."""
    try:
        return judge(load(root), diagnosed)
    except Exception:  # noqa: BLE001
        logs = {k: read_text(Path(root) / name) for k, name in LEAK_LOGS.items()}
        return judge({**nothing(), **logs, "unforeseen": True}, None)  # a leak is still a finding


# ----------------------------------------------------------------- output
def shown(value, at_most):
    """Two decimals, rounded away from passing: 99.999 reads 99.99, never 100.00."""
    if value is None:
        return "—"
    step = math.ceil if at_most else math.floor
    return f"{step(value * 100) / 100:.2f}"


def markdown(report):
    out = [report["headline"], "", f"Next: {NEXT[report['next']]}."]
    if report["stopped_early"]:
        e = report["stopped_early"]
        out += ["", f"Stopped early: the mean over the first {e['after_hour']} hours was {shown(e['mean_so_far'], False)} a minute, "
                f"and the best hour had {shown(e['best_hour'], False)}."
                + (f" The {WINDOW_HOURS - e['after_hour']} hours left would have needed {shown(e['needed_after'], True)} a minute."
                   if e["needed_after"] is not None else "")
                + " A mean over a part of the window doesn't say where the whole would have ended."
                * (e["after_hour"] < WINDOW_HOURS)]
    if report["lodestar_failure"]:
        f = report["lodestar_failure"]
        cause = f["diagnosed"] or f["cause"]
        out += ["", f"Lodestar's failure: {FAILURES[f['what']]} (cause: {cause}"
                + (", the runner's diagnosis)." if f["diagnosed"] else ").")]
    for title, keys, texts in (("Security findings", report["security_findings"], FINDINGS),
                               ("Also wrong with the run" if report["judged_at_step"] == 1 else "Why the run doesn't count",
                                report["invalid"], INVALID),
                               ("Notes", report["notes"], NOTES)):
        if keys:
            out += ["", f"{title}:"] + [f"- {texts[k]}" for k in keys]
    if (report["health_checks"] or {}).get("failed"):
        h = report["health_checks"]
        out += ["", f"Health checks failed: {h['failed']} of {h['readings']} ({h['share']:.2%})."]
    if report["failed_checks"]:
        out += ["", "Analyzer checks that failed: " + ", ".join(report["failed_checks"]) + "."]
    if report["lines"]:
        out += ["", "| Line | Value | Limit | Result |", "|---|---|---|---|"]
        for name, l in report["lines"].items():
            at_most = name not in ("mean", "worst_hour")
            if name in SHORT:
                value = "over 7200 s" if l.get("over_every_bucket") else "—" if l["value"] is None else f"{l['value']} s"
                value += f", {l['samples']:.0f} samples" if number(l.get("samples")) else ""
                value += f", {l['dropped']:.0f} of them dropped" if l.get("dropped") else ""
                limit = f"at most {l['limit']} s"
            else:
                value = shown(l["value"], at_most)
                limit = f"at {'most' if at_most else 'least'} {l['limit']:g}"
            status = l["status"].replace("_", " ")
            if l.get("label"):
                status += f" ({l['label'].replace('_', ' ')})"
            title = LINES[name].format(report["memory_context"]["hours_to"])
            out.append(f"| {title} | {value} | {limit} | {status} |")
        m, slope = report["memory_context"], report["lines"]["memory_slope"]
        out += ["", f"The slope behind the memory line, hours 12 to {m['hours_to']}: {plain(slope.get('slope'))} MiB an hour, 95 % interval "
                f"{plain(slope.get('lower_bound'))} to {plain(slope['value'])}.", "", "Memory, reported and not judged:"]
        if m["hours_12_to_24"]:
            old = m["hours_12_to_24"]
            out.append(f"- Over hours 12 to 24 alone: {plain(old['slope'])} MiB an hour, 95 % interval "
                       f"{plain(old['lower_bound'])} to {plain(old['upper_bound'])}.")
            after = m["after_24"]
            out.append(f"- Stored in hours 24 to 36: {plain(after['stored_per_min'])} a minute, "
                       f"{plain(after['lowest_hour'])} in the slowest hour.")
        low, high = m["mib_per_1000_stored_ci95"] or (None, None)
        out += [f"- For each 1,000 torrents stored in hours 12 to {m['hours_to']}: {plain(m['mib_per_1000_stored'])} MiB, "
                f"95 % interval {plain(low)} to {plain(high)}, at {plain(m['stored_per_hour'])} stored an hour.",
                f"- With time alone, what's stored set aside: {plain(m['slope_from_time_alone'])} MiB an hour."]
    return "\n".join(out) + "\n"


def plain(value):
    return "—" if value is None else f"{value:.2f}"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("root", type=Path)
    parser.add_argument("--out", type=Path, required=True, help="a new folder for verdict.json and verdict.md")
    parser.add_argument("--diagnosed", choices=("lodestar", "outside"))
    args = parser.parse_args(argv)
    report = judge_folder(args.root, args.diagnosed)
    found = problems(report)
    if found:
        print(json.dumps({"withheld": len(found)}))
        return WITHHELD
    try:
        args.out.mkdir(mode=0o700)
    except OSError:
        parser.error("--out must be a new folder in an existing one")
    text = markdown(report)
    body = json.dumps(report, indent=1, sort_keys=True, allow_nan=False) + "\n"
    for name, content in (("verdict.json", body), ("verdict.md", text)):  # whole, or not there
        part = args.out / (name + ".part")
        part.write_text(content, encoding="utf-8")
        os.replace(part, args.out / name)
    print(text, end="")
    return EXIT[report["verdict"]]


if __name__ == "__main__":
    sys.exit(main())
