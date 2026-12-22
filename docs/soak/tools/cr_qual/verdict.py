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

REPORT_DIR holds:
  qual.json         {schema: 1, kind: "cr_qual_run", entry_id, preset, commit, image_id,
                    tools_commit, notice_version, fresh_folder}, written by qual.sh
  run/              collect.py's evidence, a round-mode comb run (PLACEMENT below)
  watch.json        {schema: 1, stop, vpn_ok, host_ok, hung_before_stop, pauses: [{utc,
                    seconds}]}, written whole and then renamed: the first thing that stopped the run (STOPS below, or null), whether the VPN and the
                    host were healthy then (true, false, or null for unknown), whether
                    Lodestar had already hung before it, and every VPN pause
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
import json
import math
import os
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import analyze_cr  # noqa: E402
import analyze_cr0  # noqa: E402

PASS, FAIL, NO_VERDICT = "PASS", "FAIL", "NO VERDICT"
EXIT = {PASS: 0, FAIL: 3, NO_VERDICT: 4}
WITHHELD = 5

# The lines (owner-decisions §2.123, §2.115), read from the analyzer so there's one copy.
MEAN_MIN, HOUR_MIN = analyze_cr.GATE_MEAN, analyze_cr.GATE_HOUR
SLOPE_MAX = analyze_cr0.MEMORY_FIT["bar_mib_per_hour"]
MIN_SAMPLES = analyze_cr.THIN_SAMPLES  # a latency regime with fewer isn't exercised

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
STOPS = {**OUTSIDE_STOPS, **LODESTAR_STOPS}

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
            "memory_over_1gib": "Lodestar held over 1 GiB for five readings"}
# Exit codes that say something outside asked the process to stop, or killed it.
KILLED_FROM_OUTSIDE = {0, 137, 143}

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
    "window_incomplete": "the 24 hours didn't finish",
    "rehearsal": "this was a rehearsal",
    "folder_not_fresh": "the data folder wasn't empty at the start",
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
}
FINDINGS = {
    "leak_check_failed_first": "security: a leak check failed in the first leak test",
    "leak_check_failed_second": "security: a leak check failed in the second leak test",
    "exit_is_the_uplink": "security: traffic left by the machine's own connection",
}
# The run wasn't of the candidate, so not even a crash counts against it.
NOT_THE_CANDIDATE = {"run_record_unusable", "wrong_image", "wrong_commit", "rehearsal", "segment_void"}
SETTINGS_CHECKS = {"declared_preset", "declared_switches", "safe_restart_on", "preset_stayed_declared",
                   "switches_stayed_declared"}
NOTES = {
    "second_leak_test_passed_on_retest": "the second leak test's handshake failed once, and its retest passed in full",
    "first_reading_after_first_torrents": "torrents were stored before the first reading; the folder was "
                                          "checked empty before the start",
    "first_reading_late": "the first count of torrents came late; the folder was checked empty before the start",
    "diagnosis_not_used": "a diagnosis was given, but the evidence was already clear",
    "host_samples_incomplete": "the machine's CPU and disk samples cover under 98 % of the window",
}
NEXT = {
    "promote_balanced": "CR-COMB makes the Balanced preset with these switches the default",
    "promote_aggressive": "CR-COMB makes the Aggressive preset with these switches the default",
    "aggressive_24h": "recommended: Aggressive, alone, for 24 h, as a new entry once the owner has agreed",
    "runner_memory": "the runner chooses between a longer run and a fix; Aggressive isn't run",
    "fix_then_qualify": "a fix, then a fresh qualification; Aggressive isn't run",
    "owner_choice": "the owner chooses, with both presets' figures",
    "new_entry": "a new entry from the runner, and a new VPN login; nothing is retried by itself",
    "runner_diagnosis": "the runner diagnoses the cause; until then there's no verdict",
}
LINES = {
    "mean": "24 h mean, new searchable torrents a minute",
    "worst_hour": "lowest hour, new searchable torrents a minute",
    "p50_backlog": "p50 discovery to searchable, in a backlog",
    "p95_clear": "p95 discovery to searchable, without a backlog",
    "memory_slope": "memory slope over hours 12 to 24, upper bound, MiB an hour",
}
SHORT = {"p50_backlog": "p50 line", "p95_clear": "p95 line"}


def number(value):
    """A finite number. An integer too long for a float is none, and never an exception."""
    try:
        return analyze_cr.number(value)
    except OverflowError:
        return False


# ----------------------------------------------------------------- the run's own evidence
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


def check_qual(doc):
    """qual.json, or None when any field isn't exactly what qual.sh writes."""
    if (doc is None or not known_format(doc) or doc.get("kind") != "cr_qual_run"
            or KEYED["entry_id"].fullmatch(str(doc.get("entry_id"))) is None
            or re.fullmatch(r"[0-9a-f]{40}", str(doc.get("tools_commit"))) is None
            or type(doc.get("notice_version")) is not int or not 0 < doc["notice_version"] < 1000
            or not isinstance(doc.get("preset"), str) or doc["preset"] not in ARM
            or re.fullmatch(r"[0-9a-f]{40}", str(doc.get("commit"))) is None
            or re.fullmatch(r"sha256:[0-9a-f]{64}", str(doc.get("image_id"))) is None
            or not isinstance(doc.get("fresh_folder"), bool)):
        return None
    return doc


def check_watch(doc):
    """watch.json with its pauses parsed, or None. An unknown stop is unusable, never ignored."""
    if doc is None or not known_format(doc) or "stop" not in doc or not isinstance(doc.get("hung_before_stop"), bool):
        return None
    stop, pauses = doc["stop"], doc.get("pauses")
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
        out.append((t, p["seconds"]))
    if stop is None and (doc["hung_before_stop"] or not (doc["vpn_ok"] is True and doc["host_ok"] is True)):
        return None  # nothing stopped it, yet something wasn't known to be healthy: contradictory
    return {"stop": stop, "vpn_ok": doc["vpn_ok"], "host_ok": doc["host_ok"], "pauses": sorted(out),
            "hung_before_stop": doc["hung_before_stop"]}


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
    if not failed:
        return "pass" if lines[-1] == "ok leak_test" else "missing"
    if HANDSHAKE in failed and failed <= HANDSHAKE_ONLY:
        return "handshake"
    if failed != {"leak_test"} and all(f == "leak_test" or f in HANDSHAKE_ONLY or NOT_A_LEAK.fullmatch(f) for f in failed):
        return "not_run"
    return "leak"


def lodestar_failure(result, watch, last_anon, vpn_trouble=False):
    """(failure code, cause) when Lodestar itself stopped the run, else (None, None). The cause
    is `lodestar`, `outside` or `unclear`: Lodestar's only when the VPN and the host are both
    known to have been healthy. `vpn_trouble`: the evidence itself shows the VPN wasn't."""
    if watch is not None and watch["stop"] in CAUSE_STOPS:
        return None, None  # that came first, and the run is invalid for it
    reason = str((result or {}).get("reason") or "")
    failure, clear = COLLECTOR_FAILURES.get(reason), reason not in UNCLEAR_REASONS
    if watch is not None and watch["hung_before_stop"]:
        failure = failure or "lodestar_hung"
    elif watch is not None and watch["stop"] in DELIBERATE_STOPS:
        clear = False  # an exit code of its own, below, still says which came first
    if failure is None and reason.startswith("process_exited"):
        failure = "lodestar_exited"
        shutdown = result.get("shutdown")
        code = shutdown.get("exit_code") if isinstance(shutdown, dict) else None
        if result.get("oom_killed") is True:
            # Killed for memory: its own doing only if it held over 1 GiB; else the host ran short.
            clear = number(last_anon) and last_anon > 2 ** 30
        else:
            clear = isinstance(code, int) and not isinstance(code, bool) and code not in KILLED_FROM_OUTSIDE
    if failure is None and watch is not None and watch["stop"] in LODESTAR_STOPS:
        failure = watch["stop"]
    if failure is None:
        return None, None
    healthy = [False if vpn_trouble else None if watch is None else watch["vpn_ok"],
               None if watch is None else watch["host_ok"]]
    if False in healthy:  # known trouble settles it, whatever else is unknown
        return failure, "outside"
    return failure, "lodestar" if clear and None not in healthy else "unclear"


def exit_problems(rows, uplink):
    """The exit's salted hash: one value through the run, read within 90 s of every hour
    boundary, and never the machine's own."""
    reads, bounds = [], []
    for r in rows:
        row = r["row"]
        tries = [(r["utc"], row.get("egress"))]
        tries += [(utc(x.get("utc")), x) for x in row.get("egress_retries") or [] if isinstance(x, dict)]
        reads += [(t, x["hash"]) for t, x in tries if t is not None and isinstance(x, dict)
                  and x.get("read") == "ok" and isinstance(x.get("hash"), str)]
        if row.get("boundary"):
            bounds.append(r["utc"])
    out = []
    late = timedelta(seconds=analyze_cr.BOUNDARY_LATE)
    if not bounds or not all(any(timedelta(0) <= t - b <= late for t, _ in reads) for b in bounds):
        out.append("exit_not_checked")
    if len({h for _, h in reads}) > 1:
        out.append("exit_changed")
    if not isinstance(uplink, str) or not uplink:
        out.append("exit_not_checked")
    elif any(h == uplink for _, h in reads):
        out.append("exit_is_the_uplink")
    return sorted(set(out))


def arm_entry(preset, digest):
    """The declaration entry analyze_cr.py judges the arm against. Its own declaration schema
    needs round 1's 8 vCPUs, comparator and registry digest, so it's built here; the image is
    checked by id in `invalid_reasons`, and `digest` only restates what Docker reported."""
    return {**PLACEMENT, "arm": ARM[preset], "role": "candidate", "preset": preset, "switches": dict(SWITCHES),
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


def judge_lines(segment):
    num = segment.get("numerator") or {}
    hours = [h.get("net_per_min") for h in num.get("hourly") or []]
    whole = len(hours) == 24 and all(number(h) for h in hours)
    regimes = segment.get("latency_regimes")
    out = {"mean": at_least((num.get("window") or {}).get("mean_net_per_min"), MEAN_MIN),
           "worst_hour": at_least(min(hours) if whole else None, HOUR_MIN),
           "p50_backlog": latency_line(regimes, "backlog"), "p95_clear": latency_line(regimes, "clear"),
           "memory_slope": memory_line(segment.get("memory"))}
    out["worst_hour"]["hours_under"] = sum(h < HOUR_MIN for h in hours) if whole else None
    if out["p50_backlog"]["status"] == out["p95_clear"]["status"] == "not_exercised":
        for name in ("p50_backlog", "p95_clear"):  # nothing says how fast torrents became searchable
            out[name]["status"] = "not_measured"
    return out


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


def next_step(verdict, preset, failed, invalid, lines):
    if verdict == PASS:
        return f"promote_{preset}"
    if verdict == NO_VERDICT:
        return "runner_diagnosis" if "cause_unclear" in invalid else "new_entry"
    if preset == "aggressive":
        return "owner_choice"
    if failed:
        return "fix_then_qualify"
    missed = {k for k, l in lines.items() if l["status"] == "missed"}
    if "memory_slope" in missed:  # the runner's: a memory miss never starts an Aggressive run
        return "runner_memory"
    return "aggressive_24h" if missed & {"mean", "worst_hour"} else "fix_then_qualify"


def headline(verdict, lines, leaks):
    """The first line: the verdict, a line that wasn't exercised, and a leak test that failed or
    gave no result, so its silence is never read as "no leak". `leaks` is (name, state) pairs."""
    more = [f"{SHORT[k]} not exercised" for k in SHORT if verdict == PASS and lines[k]["status"] == "not_exercised"]
    more += [f"the {name} leak test " + ("found a leak" if state == "leak" else "didn't run in full")
             for name, state in leaks if state != "pass"]
    return ", ".join([verdict] + more)


def judge(evidence, diagnosed=None):
    """The report, from `load`'s evidence."""
    qual, watch, result = evidence["qual"], evidence["watch"], evidence["result"]
    segment = evidence["segment"]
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

    trouble = bool(watch and pause_stop(watch["pauses"])) or bool({"exit_changed", "exit_is_the_uplink"} & set(evidence["exit"]))
    failure, cause = lodestar_failure(result, watch, evidence["last_anon"], trouble)
    settled = cause
    if diagnosed is not None:
        if cause == "unclear":
            settled = diagnosed
        else:
            notes.add("diagnosis_not_used")
    if failure and settled != "lodestar":
        invalid.add("cause_unclear" if settled == "unclear" else "cause_outside")

    if result is None:
        invalid.add("collector_lost")
    elif result.get("reason") != "baseline_window_complete" and not failure and \
            not (watch and watch["stop"]):
        invalid.add("window_incomplete")
    failed_checks = []
    if segment is None:
        invalid.add("evidence_unreadable")
    else:
        if segment.get("rehearsal") is not False:
            invalid.add("rehearsal")
        if segment.get("window_hours") != 24 or "numerator" not in segment:
            invalid.add("window_incomplete")
        failed_checks = sorted({c["check"] for c in segment.get("checks") or []
                                if not c["ok"] and c["effect"] in ("invalid", "missing", "void")})
        if SETTINGS_CHECKS & set(failed_checks):
            invalid.add("segment_void")
        if any(not c["ok"] and c["effect"] == "not_measured" for c in segment.get("checks") or []):
            notes.add("first_reading_late")
        if failed_checks == ["fresh_store_at_start"] and qual is not None and qual["fresh_folder"] is True:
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

    lines = judge_lines(segment) if segment is not None and "numerator" in segment else None
    failed = failure if settled == "lodestar" and not invalid & NOT_THE_CANDIDATE else None
    verdict, step = decide(failed, invalid, lines)
    preset = qual["preset"] if qual else None
    host = evidence["host"]
    if host is None or host["coverage"] < 0.98:
        notes.add("host_samples_incomplete")
    timeline = (segment or {}).get("timeline") or {}
    peak = ((segment or {}).get("resources") or {}).get("peak_private_bytes")
    cores = ((segment or {}).get("resources") or {}).get("cpu_cores_mean")
    return {
        "schema": 1, "kind": "cr_qual_verdict", "headline": headline(verdict, lines, leaks), "verdict": verdict,
        "judged_at_step": step, "preset": preset,
        **{k: qual[k] if qual else None for k in ("entry_id", "commit", "image_id", "tools_commit", "notice_version")},
        "window_start_utc": timeline.get("window_start_utc"), "window_end_utc": timeline.get("window_end_utc"),
        "lines_judged": step >= 3, "lines": lines,
        "hourly_net_per_min": [h.get("net_per_min") for h in segment["numerator"].get("hourly") or []] if lines else None,
        "lodestar_failure": {"what": failure, "cause": cause, "diagnosed": diagnosed if settled != cause else None}
        if failure else None,
        "invalid": sorted(invalid), "failed_checks": failed_checks,
        "security_findings": sorted(findings), "notes": sorted(notes),
        "next": next_step(verdict, preset, failed, invalid, lines),
        "vpn_pauses": {"count": len(watch["pauses"]), "longest_seconds": max((s for _, s in watch["pauses"]), default=0)}
        if watch else None,
        "leak_tests": {"first": first, "second": second, "second_retest": retest},
        "resources": {"host": host, "lodestar_cpu_cores_mean": cores,
                      "lodestar_peak_private_mib": round(peak / 2 ** 20, 1) if number(peak) else None},
    }


# ----------------------------------------------------------------- what may leave the machine
TIME = re.compile(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{1,6})?Z")
CHECK = re.compile(r"[A-Za-z0-9_]{1,64}")
KEYED = {"entry_id": re.compile(r"G-cr-qual-[0-9]{1,3}"),
         "commit": re.compile(r"[0-9a-f]{40}"), "tools_commit": re.compile(r"[0-9a-f]{40}"), "image_id": re.compile(r"sha256:[0-9a-f]{64}"),
         "window_start_utc": TIME, "window_end_utc": TIME}
WORDS = (set(EXIT) | set(ARM) | set(INVALID) | set(FINDINGS) | set(NOTES) | set(NEXT) | set(FAILURES)
         | {"cr_qual_verdict", "met", "missed", "not_measured", "not_exercised", "straddles", "clearly_over",
            "lodestar", "outside", "unclear", "pass", "handshake", "leak", "not_run", "missing"})
HEADLINE = (set(EXIT) | {f"{s} not exercised" for s in SHORT.values()}
            | {f"the {n} leak test {what}" for n in ("first", "second") for what in ("found a leak", "didn't run in full")})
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
                             "host")), "unforeseen": False, "exit": ["exit_not_checked"]}


def load(root):
    """Everything `judge` reads. Evidence that can't be read is None, never a guess."""
    root = Path(root)
    run_dir = root / "run"
    qual, run = check_qual(read_json(root / "qual.json")), read_json(run_dir / "run.json")
    result = read_json(run_dir / "result.json")
    out = {**nothing(), **{k: read_text(root / name) for k, name in LEAK_LOGS.items()}, "qual": qual, "run": run, "result": result, "watch": check_watch(read_json(root / "watch.json"))}
    if qual is None or run is None:
        return out
    try:
        rows = analyze_cr.load_rows(run_dir, "comb")
        anon = [r["row"].get("private_bytes") for r in rows if number(r["row"].get("private_bytes"))]
        out["last_anon"] = anon[-1] if anon else None
        out["exit"] = exit_problems(rows, (run.get("network_identity") or {}).get("uplink_hash"))
        out["segment"] = analyze_cr.analyze_segment(
            run_dir, None, {"arms": [arm_entry(qual["preset"], run.get("image_digest"))]})
    except Exception:  # noqa: BLE001: malformed evidence of any shape is unreadable, never a verdict
        out["segment"] = None
        return out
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
    judged = report["lines_judged"]
    out = [report["headline"], "", f"Next: {NEXT[report['next']]}."]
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
            status = l["status"].replace("_", " ") if judged else "not judged"
            if judged and l.get("label"):
                status += f" ({l['label'].replace('_', ' ')})"
            out.append(f"| {LINES[name]} | {value} | {limit} | {status} |")
    return "\n".join(out) + "\n"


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
