#!/usr/bin/env python3
"""Read aggregate CR-0 collector evidence; never contact or modify the crawler."""

import argparse
import hashlib
from datetime import datetime, timezone
from collections import Counter
import json
import math
from pathlib import Path
import re
import sys

PHASES = ("startup", "warmup", "baseline")
COUNTERS = tuple("dht_" + name + "_total" for name in (
    "peer_admitted", "peer_rejected", "peer_cancelled", "peer_rejection_reasons", "peer_ack_failed", "peer_command_full", "peer_command_closed", "lookups_completed",
    "lookup_deadlines", "sample_stale", "sample_deferred", "queries_out",
    "responses_in", "timeouts", "packets_in", "packets_out", "harvested",
    "harvest_dropped",
)) + tuple(name + "_total" for name in (
    "fetch_attempts", "fetch_success", "fetch_failures", "fetch_lost",
    "fetch_finder_full", "fetch_finder_closed", "fetch_lookup_unaccepted", "fetch_retry_unaccepted", "fetch_evicted_service",
    "writer_stored", "writer_errors", "writer_transactions", "search_errors",
))
# peer_requests and sample_frontier are the limits of a build older than the gauges; any other
# is held to its preset's and its switches' (`sample_limits`).
BOUNDS = {
    "peer_requests": (("dht_peer_active", "dht_peer_queued"), 32),
    "sampler_states": (("dht_sample_cooling", "dht_sample_inflight"), 200000),
    "sample_frontier": (("dht_sample_frontier",), 20000),
    "outstanding_rpcs": (("dht_outstanding",), None),
    "pool_lookups": (("fetch_lookups",), 256),
}
# The actor's outstanding-RPC cap per intensity preset (`Intensity::max_outstanding`).
OUTSTANDING_RPCS = {"low": 256, "balanced": 1024, "aggressive": 4096}
# Lookup slots per preset with dht.preset_slots on (`Intensity::peer_slots`), and one of the
# sampler's two queues (MAX_FRONTIER). As in linux/collect.py and cr0-common.ps1.
PRESET_SLOTS = {"low": 32, "balanced": 128, "aggressive": 256}
BASE_SLOTS = 32  # dht.preset_slots off
MAX_FRONTIER = 20000
GAUGES = ("working_set_bytes", "private_bytes", "handles", "threads", "cpu_seconds")
CORE_COUNTERS = ("writer_stored_total", "writer_errors_total", "fetch_attempts_total",
                 "fetch_success_total", "dht_peer_admitted_total", "dht_peer_rejected_total",
                 "dht_lookups_completed_total")
STOP_REASONS = {
    "baseline_window_complete", "operator_stop", "collector_error", "evidence_write_error",
    "disk_monitor_failed", "disk_reserve_reached", "redirected_logs_limit",
    "embedded_ui_mismatch", "service_process_exited",
    "overall_deadline_without_complete_baseline", "three_consecutive_health_failures",
    "three_consecutive_metrics_failures", "three_consecutive_capacity_violations",
    "rss_over_1GiB_for_five_samples", "process_memory_over_1GiB_for_five_samples",
    "active_peer_requests_without_completion_for_five_minutes", "sampling_gap_voids_memory_window",
}
# The binding memory gate (owner, 2026-10-30, #189; docs/decisions/2026-10-30-CR-0-acceptance.md):
# the OLS slope of anonymous private memory over baseline hours 12-24, judged by
# the upper bound of its 95% confidence interval.
MEMORY_FIT = {"field": "private_bytes", "from_hour": 12.0, "to_hour": 24.0,
              "bar_mib_per_hour": 2.0, "min_samples": 30,
              # The report's allowed gap (collection_quality.maximum_allowed_gap_seconds).
              "max_gap_seconds": 180}
SERIES = re.compile(r"^lodestar_([a-z_]+)(\{[^\r\n]*\})?\s+(\S+)(?:\s+\d+)?$")


# Only fixed, documented enums may leave the private evidence directory.
BREAKDOWNS = {
    "fetch_failures_total": ("kind", {"no_peers", "timed_out", "refused", "encryption_failed", "oversize", "invalid", "unreachable", "hash_mismatch"}),
    "fetch_lost_total": ("reason", {"no_peers", "timed_out", "refused", "encryption_failed", "oversize", "invalid", "blocked", "evicted", "gave_up", "unreachable"}),
    "dht_peer_rejection_reasons_total": ("reason", {"capacity", "paused", "caller_closed"}),
    "fetch_evicted_service_total": ("stage", {"unaccepted", "lookup", "peers", "fetch"}),
}


def safe_label(name, labels):
    if name not in BREAKDOWNS:
        return None
    key, allowed = BREAKDOWNS[name]
    match = re.fullmatch(r'\{' + key + r'="([a-z_]+)"\}', labels)
    return match[1] if match and match[1] in allowed else None


def freshness(rows, now):
    if not rows:
        return "unknown"
    try:
        stamp = datetime.fromisoformat(rows[-1]["time"].replace("Z", "+00:00"))
        age = (now - stamp).total_seconds()
        return "fresh_observations" if 0 <= age <= 180 else "stale_observations"
    except (KeyError, ValueError, TypeError):
        return "unknown"


def number(value):
    return (isinstance(value, (int, float)) and not isinstance(value, bool)
            and math.isfinite(value) and value >= 0)


def read_json(path):
    with path.open(encoding="utf-8-sig") as stream:
        try:
            value = json.load(stream)
        except RecursionError:
            raise ValueError(f"Malformed {path.name}: nested too deeply") from None
    if not isinstance(value, dict):
        raise ValueError(f"Expected an object in {path.name}")
    return value


def parse_prom(text):
    """Keep only known counters; labels stay internal and never enter reports."""
    counters = {}
    for line in text.splitlines():
        match = SERIES.fullmatch(line)
        if not match or match[1] not in COUNTERS:
            continue
        name, labels, raw = match.groups()
        value = float(raw)
        if not number(value):
            raise ValueError("Nonfinite or negative counter")
        series = counters.setdefault(name, {})
        if (labels or "") in series:
            raise ValueError("Duplicate counter series")
        series[labels or ""] = value
    return counters


SEARCH_SERIES = re.compile(
    r'^lodestar_(search_commits_total|search_mmap_cache_entries|search_segments)'
    r'(?:\{index="([a-z_0-9]{1,24})"\})? ('
    + r"[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?" + r")\r?$")
# X-mem-gauges: which heap the anonymous memory is in (docs/metrics.md, "Memory
# attribution"). Each may be absent: older binaries, and the /proc ones off Linux.
MEMORY_GAUGES = (
    "mem_rss_anon_bytes", "mem_rss_file_bytes", "mem_anon_huge_bytes",
    "mem_mimalloc_committed_bytes", "mem_mimalloc_peak_committed_bytes",
    "mem_sqlite_bytes", "mem_sqlite_highwater_bytes",
)
SEGMENT_INDEXES = ("main", "files")
MEMORY_SERIES = re.compile(
    r"^lodestar_(" + "|".join(MEMORY_GAUGES) + r") ([0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)\r?$")


# --- screen core (X-soak-screen). Identical in analyze_cr0.py and linux/collect.py;
# test_screen.py fails if the two copies differ. Early warning only: it never
# reads or changes the gate's inputs, window, bar or verdict.
SCREEN_INPUT = re.compile(
    r'^lodestar_(search_mmap_cache_entries|search_segments|mem_anon_mappings|mem_mimalloc_committed_bytes'
    r'|mem_rss_anon_bytes|fetch_held_bytes)(?:\{(index|size)="([a-z_0-9]{1,24})"\})? ([0-9]+(?:\.[0-9]+)?)\r?$')
SCREEN_INDEXES = ("main", "files")


def screen_inputs(values, text):
    """One sample's screen inputs: {name: value}, a missing one left out."""
    out = {}
    for key, name in (("stored", "torrents"), ("fetch_pending", "fetch_pending")):
        v = values.get(name)
        try:  # an integer too big for a float raises; it's absent, like a non-finite one
            v = float(v) if isinstance(v, (int, float)) and not isinstance(v, bool) else None
        except OverflowError:
            v = None
        if v is not None and math.isfinite(v) and v >= 0:
            out[key] = v
    for line in text.splitlines():
        m = SCREEN_INPUT.fullmatch(line)
        if not m:
            continue
        name, label, value, raw = m.groups()
        key = {("search_mmap_cache_entries", "index"): "mmap_cache_entries",
               ("search_segments", "index"): "segments",
               ("mem_anon_mappings", "size"): "anon_mappings",
               ("mem_mimalloc_committed_bytes", None): "mimalloc_committed_mib",
               ("mem_rss_anon_bytes", None): "rss_anon_mib",
               ("fetch_held_bytes", None): "fetch_held_mib"}.get((name, label))
        if key is None or (label == "index" and value not in SCREEN_INDEXES):
            continue
        if label == "size":
            if value != "128k_512k":
                continue
            key = "anon_mappings_128k_512k"
        elif label == "index":
            key = f"{key}[{value}]"
        scale = 2**20 if key.endswith("_mib") else 1
        if math.isfinite(float(raw)):  # a value too long for a float is absent, never ok
            out.setdefault(key, float(raw) / scale)
    for index in SCREEN_INDEXES:
        entries, segments = out.get(f"mmap_cache_entries[{index}]"), out.get(f"segments[{index}]")
        if entries is not None and segments is not None:
            out[f"mmap_cache_excess[{index}]"] = entries - SCREEN_FILES_PER_SEGMENT * segments
    # Anonymous memory mimalloc doesn't account for: in musl builds, where it holds the
    # Rust and C heaps, that's everything else (r4's C heap grew here, outside it).
    rss, committed = out.get("rss_anon_mib"), out.get("mimalloc_committed_mib")
    if rss is not None and committed is not None:
        out["anon_outside_mimalloc_mib"] = rss - committed
    return out


SCREEN_FILES_PER_SEGMENT = 8  # thresholds' in_run.files_per_segment; checked on load
# Each in-run counter: (threshold key, kind, input). Growth is the OLS slope of the
# input against stored torrents, per 1,000; a bound is the value at the checkpoint.
# Counters in SCREEN_INFO are computed and shown, and never trip or hold back ok.
SCREEN_COUNTERS = (
    ("mmap_cache_entries_per_1000_stored", "growth", "mmap_cache_entries[]"),
    ("mmap_cache_excess", "bound", "mmap_cache_excess[]"),
    ("segments_per_1000_stored", "growth", "segments[]"),
    ("segments", "bound", "segments[]"),
    ("anon_mappings_128k_512k_per_1000_stored", "growth", "anon_mappings_128k_512k"),
    ("anon_mappings_128k_512k", "bound", "anon_mappings_128k_512k"),
    ("mimalloc_committed_mib_per_1000_stored", "growth", "mimalloc_committed_mib"),
    ("mimalloc_committed_mib", "bound", "mimalloc_committed_mib"),
    ("anon_outside_mimalloc_mib_per_1000_stored", "growth", "anon_outside_mimalloc_mib"),
    ("fetch_pending", "bound", "fetch_pending"),
    ("fetch_held_mib", "bound", "fetch_held_mib"),
)
SCREEN_INFO = ("mimalloc_committed_mib_per_1000_stored",)  # read 37.79 on the passing r5
# A counter in one of these states has no reading; the checkpoint decides without it
# and names it. Any other state that isn't ok or a trip (unusable) holds back ok.
SCREEN_MISSING = ("absent", "absent_at_checkpoint", "too_few_samples", "too_little_stored")
# The judged memory counters. With none of them read, a checkpoint that would be ok is
# `unjudged` instead: an ok on structure alone isn't evidence of clean memory (r4's rc.3).
SCREEN_MEMORY = ("anon_mappings_128k_512k_per_1000_stored", "anon_mappings_128k_512k",
                 "mimalloc_committed_mib", "anon_outside_mimalloc_mib_per_1000_stored")


def screen_config(thresholds):
    """The in-run part of a parsed thresholds file; ValueError if it isn't the schema."""
    run = thresholds.get("in_run") if isinstance(thresholds, dict) else None
    if (not isinstance(run, dict) or thresholds.get("schema_version") != 1
            or run.get("files_per_segment") != SCREEN_FILES_PER_SEGMENT
            or run.get("checkpoints_hours") != [3, 6, 12]):
        raise ValueError("Unsupported screen thresholds")
    for key in ("min_samples", "min_stored_spread", "checkpoint_tolerance_seconds"):
        v = run.get(key)  # json.loads accepts NaN and Infinity
        if not isinstance(v, (int, float)) or isinstance(v, bool) or not math.isfinite(v) or v <= 0:
            raise ValueError(f"Invalid screen setting {key}")
    counters = run.get("counters")
    if not isinstance(counters, dict) or set(counters) != {c[0] for c in SCREEN_COUNTERS}:
        raise ValueError("Screen counters don't match the screen")
    for name, c in counters.items():
        if name in SCREEN_INFO:  # information only: no threshold to trip
            if not isinstance(c, dict) or c.get("trips") != "never" or "value" in c:
                raise ValueError(f"Invalid screen information counter {name}")
            continue
        v = c.get("value") if isinstance(c, dict) else None
        if (not isinstance(v, (int, float)) or isinstance(v, bool) or not math.isfinite(v)
                or c.get("trips") != "above"):
            raise ValueError(f"Invalid screen threshold {name}")
    return run


def screen_slope(pairs):
    n = len(pairs)
    mx, my = sum(x for x, _ in pairs) / n, sum(y for _, y in pairs) / n
    # A product, not `** 2`: a float power raises OverflowError past about 1e154,
    # and a spread too wide to square is no reading (the caller's unusable path).
    sxx = sum((x - mx) * (x - mx) for x, _ in pairs)
    if not math.isfinite(sxx):
        return math.nan
    return None if sxx == 0 else sum((x - mx) * (y - my) for x, y in pairs) / sxx


def screen_checkpoint(points, last_hour, hour, run):
    """One checkpoint. `points` are (baseline hours, inputs) of every usable baseline
    sample of one process, in order; `last_hour` is the latest baseline row's hour,
    usable or not. Only samples at or before `hour` count. A counter trips when its
    value is strictly above its threshold. The checkpoint trips on any trip; else it
    is ok when a counter is ok and none is unusable. Either way it names each counter
    with no reading (`without`); with no reading at all it is not_available."""
    out = {"hour": hour, "status": "not_available", "counters": {}}
    if last_hour is None or last_hour < hour:
        out["reason"] = "not_reached"
        return screen_line(out)
    window = [(h, p) for h, p in points if h <= hour]
    if not window or window[-1][0] < hour - run["checkpoint_tolerance_seconds"] / 3600:
        out["reason"] = "no_sample_at_checkpoint"
        return screen_line(out)
    at = window[-1][1]
    for name, kind, key in SCREEN_COUNTERS:
        info = name in SCREEN_INFO
        limit = None if info else run["counters"][name]["value"]
        keys = ([(f"{name}[{i}]", key.replace("[]", f"[{i}]")) for i in SCREEN_INDEXES]
                if key.endswith("[]") else [(name, key)])
        for label, k in keys:
            r = {"kind": kind, "threshold": limit, "value": None}
            if info:
                r["info"] = True
            if not any(k in p for _, p in window):
                r["status"] = "absent"
            elif kind == "bound":
                r["value"] = at.get(k)
                r["status"] = "absent_at_checkpoint" if r["value"] is None else (
                    "info" if info else "trip" if r["value"] > limit else "ok")
            else:
                pairs = [(p["stored"] / 1000, p[k]) for _, p in window if k in p and "stored" in p]
                stored = [x * 1000 for x, _ in pairs]
                if len(pairs) < run["min_samples"]:
                    r["status"] = "too_few_samples"
                elif max(stored) - min(stored) < run["min_stored_spread"]:
                    r["status"] = "too_little_stored"
                else:
                    r["value"] = screen_slope(pairs)
                    r["status"] = "info" if info else "trip" if r["value"] > limit else "ok"
            if r["value"] is not None and not math.isfinite(r["value"]):
                # Sums of huge finite inputs overflow; a slope that isn't a number is no reading.
                r.update(value=None, status="unusable")
            out["counters"][label] = r
    states = [(n, r["status"]) for n, r in out["counters"].items() if not r.get("info")]
    trips = [n for n, s in states if s == "trip"]
    missing = [f"{s}:{n}" for n, s in states if s in SCREEN_MISSING]
    if trips:
        out.update(status="trip", counter=trips[0])
    elif any(s == "ok" for _, s in states) and all(s == "ok" or s in SCREEN_MISSING for _, s in states):
        out["status"] = "ok"
    if out["status"] != "not_available" and missing:
        out["without"] = missing
    memory = [f"{s}:{n}" for n, s in states if n in SCREEN_MEMORY]
    if out["status"] == "ok" and all(m.split(":", 1)[0] in SCREEN_MISSING for m in memory):
        out.update(status="unjudged", memory_missing=memory)
    if out["status"] == "not_available":  # an unusable reading first: it's the cause
        out["reason"] = next((f"{s}:{n}" for n, s in states if s != "ok" and s not in SCREEN_MISSING),
                             next(f"{s}:{n}" for n, s in states if s != "ok"))
    return screen_line(out)


def screen_line(out):
    if out["status"] == "trip":
        r = out["counters"][out["counter"]]
        v = r["value"]
        shown = f"{v:.2f}" if abs(v) < 1e9 else f"{v:.3e}"  # a short line, whatever the value
        out["line"] = f"trip({out['counter']}, {shown}, {r['threshold']:g})"
    elif out["status"] == "ok":
        out["line"] = f"ok(without {', '.join(out['without'])})" if out.get("without") else "ok"
    elif out["status"] == "unjudged":
        out["line"] = f"unjudged(no memory inputs: {', '.join(out['memory_missing'])})"
    else:
        out["line"] = f"not_available({out['reason']})"
    return out


def screen_overall(checkpoints):
    """The run so far: the first trip, else ok when every reached checkpoint is ok."""
    reached = [c for c in checkpoints if c.get("reason") != "not_reached"]
    trip = next((c for c in reached if c["status"] == "trip"), None)
    if trip:
        return {"status": "trip", "line": trip["line"], "hour": trip["hour"]}
    if reached and all(c["status"] == "ok" for c in reached):
        without = list(dict.fromkeys(m for c in reached for m in c.get("without", [])))
        if without:
            return {"status": "ok", "line": f"ok(without {', '.join(without)})", "without": without}
        return {"status": "ok", "line": "ok"}
    first = next((c for c in reached if c["status"] != "ok"), None)  # unjudged is never ok
    if first is None:
        return {"status": "not_available", "line": "not_available(not_reached)"}
    return {"status": first["status"], "line": first["line"]}
# --- end of screen core


def parse_search(text):
    """CR-COL-4: the commit counter and the per-index mmap-cache gauge, if present.

    X-mem-gauges adds the per-index segment count. Returns {} when the snapshot
    has none of them (older binaries, such as r3's).
    """
    out = {}
    for line in text.splitlines():
        match = SEARCH_SERIES.fullmatch(line)
        if not match:
            continue
        name, index, raw = match.groups()
        value = float(raw)
        if not number(value):
            continue
        if name == "search_commits_total" and index is None:
            out.setdefault("commits", value)
        elif name == "search_mmap_cache_entries" and index is not None:
            out.setdefault("mmap_cache", {}).setdefault(index, value)
        elif name == "search_segments" and index in SEGMENT_INDEXES:
            out.setdefault("segments", {}).setdefault(index, value)
    return out


def parse_memory(text):
    """X-mem-gauges: the memory attribution gauges present in a snapshot, first value kept."""
    out = {}
    for line in text.splitlines():
        match = MEMORY_SERIES.fullmatch(line)
        if match and number(float(match[2])):
            out.setdefault(match[1], float(match[2]))
    return out


# The prefixes of the series the screen reads (SCREEN_INPUT); only these lines are kept.
SCREEN_PREFIXES = ("lodestar_search_mmap_cache_entries", "lodestar_search_segments", "lodestar_mem_anon_mappings",
                   "lodestar_mem_mimalloc_committed_bytes", "lodestar_mem_rss_anon_bytes",
                   "lodestar_fetch_held_bytes")


BUILD_SERIES = re.compile(
    r'^lodestar_(?:(dht_lookup_slots_capacity)|dht_switch\{switch="(preset_slots|sample_backoff_escalate)"\})'
    r' ([0-9]+(?:\.[0-9]+)?)\r?$')


def parse_build(text):
    """What a snapshot says of the build's own limits: the lookup slots, and two switches."""
    out = {}
    for line in text.splitlines():
        match = BUILD_SERIES.fullmatch(line)
        if match:
            out.setdefault(match[1] or match[2], float(match[3]))
    return out


def preset_slots(build, intensity):
    """The lookup slots a build has by its preset and its switch, whatever its gauge says."""
    return BASE_SLOTS if build.get("preset_slots") == 0 else PRESET_SLOTS[intensity]


def sample_limits(row, intensity):
    """The two limits one sample is held to, from what its build says; {} for a build that says
    nothing (older than the gauges: `BOUNDS`). The preset is the ceiling, so a wrong slots gauge
    can't raise the limit that has to catch it. A gauge that is missing, or 0 until the DHT has
    started, is no limit: the preset counts then. As Get-SoakLimits in cr0-common.ps1.
    A sample whose snapshot can't be read is held to what the nearest one said (`lend_builds`)."""
    build = row.get("build", row.get("near_build"))
    if not build:
        return {}
    most = preset_slots(build, intensity)
    return {"peer_requests": int(min(build.get("dht_lookup_slots_capacity") or most, most)),
            "sample_frontier": MAX_FRONTIER * (1 if build.get("sample_backoff_escalate") == 0 else 2)}


def other_slots(rows, intensity):
    """Slots gauges that aren't the preset's number: [[said, preset's, samples], ...]."""
    seen = Counter()
    for row in rows:
        build = row.get("build") or {}
        said = build.get("dht_lookup_slots_capacity")
        if usable(row) and said and said != preset_slots(build, intensity):
            seen[said, preset_slots(build, intensity)] += 1
    return [[said, most, count] for (said, most), count in sorted(seen.items())]


def lend_builds(rows):
    """A sample without a readable snapshot gets, as `near_build`, what the nearest sample of the
    same process said of its build: one process is one build. `build` itself stays absent, so
    nothing counts the sample as having said it. With no such sample, nothing is lent."""
    said = {}
    for row in rows:
        if row.get("build"):
            said.setdefault(identity(row), []).append(row)
    for row in rows:
        if "build" not in row and identity(row) in said:
            near = min(said[identity(row)], key=lambda r: abs(r["elapsed_seconds"] - row["elapsed_seconds"]))
            row["near_build"] = near["build"]


def load_rows(root, issues, screen=False):
    # One read captures a bounded snapshot even while the collector appends.
    lines = (root / "samples.jsonl").read_bytes().decode("utf-8-sig").splitlines(True)
    rows = []
    for index, line in enumerate(lines):
        try:
            row = json.loads(line)
        except RecursionError:
            raise ValueError(f"Malformed samples.jsonl line {index + 1}") from None
        except json.JSONDecodeError:
            if index == len(lines) - 1 and not line.endswith("\n"):
                issues["incomplete_tail_ignored"] += 1
                break
            raise ValueError(f"Malformed samples.jsonl line {index + 1}") from None
        if (not isinstance(row, dict) or row.get("phase") not in PHASES
                or not number(row.get("elapsed_seconds"))
                or not isinstance(row.get("values"), dict)
                or not number(row.get("process_id"))):
            raise ValueError(f"Invalid sample schema at line {index + 1}")
        if "sequence" in row and (type(row["sequence"]) is not int or row["sequence"] != index):
            raise ValueError("Invalid sample sequence")
        values = row["values"]
        row["counters"] = {name: {"": values[name]} for name in COUNTERS
                           if number(values.get(name))}
        prom = root / "metrics" / f"{row.get('sequence', index):05d}.prom"
        screen_text = ""
        if row.get("metrics_ok") is True:
            if prom.exists():
                try:
                    extra = parse_prom(prom.read_text(encoding="utf-8-sig"))
                    # Scalar counters recorded in JSONL and Prometheus must agree.
                    for name in row["counters"].keys() & extra.keys():
                        if row["counters"][name] != extra[name]:
                            raise ValueError("Snapshot mismatch")
                    row["counters"].update(extra)
                    text = prom.read_text(encoding="utf-8-sig")
                    row["search"] = parse_search(text)
                    row["memory"] = parse_memory(text)
                    row["build"] = parse_build(text)
                    if screen:  # only its own lines, and nothing at all with the screen off
                        screen_text = "\n".join(line for line in text.splitlines()
                                                if line.startswith(SCREEN_PREFIXES))
                except (ValueError, OSError):
                    issues["invalid_prom_snapshots"] += 1
                    # Keep the collector's JSON values, not partial Prom data.
            else:
                issues["missing_prom_snapshots"] += 1
        # The screen's lines, kept only when it's on (screen_report); the gate never reads them.
        if screen:
            row["screen_text"] = screen_text
        rows.append(row)
    lend_builds(rows)
    return rows


def identity(row):
    return row["process_id"], row["values"].get("start_time_seconds"), row.get("process_identity")


def usable(row):
    return row.get("metrics_ok") is True and number(identity(row)[1])


def bounds_for(intensity):
    limits = {name: limit for name, (_, limit) in BOUNDS.items()}
    limits["outstanding_rpcs"] = OUTSTANDING_RPCS[intensity]
    return limits


def run_intensity(run, override, issues):
    """The preset from --intensity, else run.json's settings. Evidence without
    one is from the collector that always ran Balanced, and is flagged."""
    value = override if override is not None else run.get("settings", {}).get("intensity")
    if value is None:
        issues["intensity_assumed_balanced"] += 1
        return "balanced"
    if not isinstance(value, str) or value.lower() not in OUTSTANDING_RPCS:
        raise ValueError("Unknown intensity preset")
    return value.lower()


def summarize(rows, max_gap, intensity="balanced"):
    limits = bounds_for(intensity)
    issues = Counter()
    phases = {}
    for phase in PHASES:
        selected = [r for r in rows if r["phase"] == phase]
        phases[phase] = {
            "samples": len(selected),
            "first_elapsed_seconds": selected[0]["elapsed_seconds"] if selected else None,
            "last_elapsed_seconds": selected[-1]["elapsed_seconds"] if selected else None,
            "observed_span_seconds": (selected[-1]["elapsed_seconds"] - selected[0]["elapsed_seconds"]
                                      if len(selected) > 1 else 0),
            "valid_interval_seconds": 0,
            "maximum_gap_seconds": 0,
            "measurement_coverage": {name: 0 for name in GAUGES},
            "health_failed_samples": sum(r.get("health") != 200 for r in selected),
            "metrics_failed_samples": sum(not usable(r) for r in selected),
            # Working set, kept under its old key for older consumers; in
            # Docker mode it's the cgroup's, page cache included.
            "rss_max_mib": max((r["working_set_bytes"] / 2**20 for r in selected
                                if number(r.get("working_set_bytes"))), default=None),
            "private_max_mib": max((r["private_bytes"] / 2**20 for r in selected
                                    if number(r.get("private_bytes"))), default=None),
            "rss_change_mib": None,
            "rss_change_mib_per_hour": None,
            "bounds": {name: {"limit": limits[name], "observed_samples": 0, "max": None,
                              "at_capacity_samples": 0, "over_capacity_samples": 0}
                       for name in BOUNDS},
            "breakdowns": {}, "hourly": {},
            "counters": {name: {"delta": 0, "covered_seconds": 0, "per_hour": None}
                         for name in COUNTERS},
        }
        p = phases[phase]
        for row in selected:
            if not usable(row):
                continue
            suppression = row["values"].get("dht_sample_suppression_seconds")
            if phase == "baseline" and number(suppression) and suppression > 0:
                issues["baseline_during_suppression"] += 1
            own = sample_limits(row, intensity)
            for name, (fields, _) in BOUNDS.items():
                limit = own.get(name, limits[name])
                if all(number(row["values"].get(f)) for f in fields):
                    total = sum(row["values"][f] for f in fields)
                    bound = p["bounds"][name]
                    # One process has one limit; the highest is shown if that ever changes.
                    bound["limit"] = max(bound["limit"], limit) if bound["observed_samples"] else limit
                    bound["observed_samples"] += 1
                    bound["max"] = max(bound["max"] or 0, total)
                    bound["at_capacity_samples"] += total == limit
                    bound["over_capacity_samples"] += total > limit

    for before, after in zip(rows, rows[1:]):
        dt = after["elapsed_seconds"] - before["elapsed_seconds"]
        if dt <= 0:
            issues["nonmonotonic_intervals"] += 1
            continue
        if dt > max_gap:
            issues["sampling_gaps"] += 1
        if before["phase"] == after["phase"]:
            p = phases[after["phase"]]
            p["maximum_gap_seconds"] = max(p["maximum_gap_seconds"], dt)
        if identity(before) != identity(after):
            issues["identity_changes"] += 1
            continue
        if PHASES.index(after["phase"]) < PHASES.index(before["phase"]):
            issues["phase_regressions"] += 1
        # Check resets even across gaps and phase transitions. Never bridge them.
        reset = set()
        if usable(before) and usable(after):
            for name in before["counters"].keys() & after["counters"].keys():
                left, right = before["counters"][name], after["counters"][name]
                if left.keys() != right.keys() or any(right[k] < left[k] for k in left):
                    reset.add(name)
            issues["counter_discontinuities"] += len(reset)
        if (before["phase"] != after["phase"] or dt > max_gap
                or not usable(before) or not usable(after)):
            continue
        p = phases[after["phase"]]
        p["valid_interval_seconds"] += dt
        for name in GAUGES:
            if number(before.get(name)) and number(after.get(name)):
                p["measurement_coverage"][name] += dt
        # Sorted: a set's order follows the hash seed, and the breakdowns and hourly
        # tables keep this insertion order, so the report would vary run to run.
        for name in sorted(before["counters"].keys() & after["counters"].keys() - reset):
            counter = p["counters"][name]
            counter["delta"] += sum(after["counters"][name].values()) - sum(before["counters"][name].values())
            counter["covered_seconds"] += dt
            for label, value in after["counters"][name].items():
                enum = safe_label(name, label)
                if enum is not None:
                    item = p["breakdowns"].setdefault(name, {}).setdefault(enum, {"delta": 0, "covered_seconds": 0})
                    item["delta"] += value - before["counters"][name][label]
                    item["covered_seconds"] += dt
            # Assign an interval to its ending hour; don't fabricate within-interval events.
            hour = str(int((after["elapsed_seconds"] - p["first_elapsed_seconds"]) // 3600))
            item = p["hourly"].setdefault(hour, {}).setdefault(name, {"delta": 0, "covered_seconds": 0})
            item["delta"] += sum(after["counters"][name].values()) - sum(before["counters"][name].values())
            item["covered_seconds"] += dt

    for phase, p in phases.items():
        selected = [r for r in rows if r["phase"] == phase]
        # A first-to-last RSS change is descriptive, not a leak diagnosis.
        span = p["observed_span_seconds"]
        if (span > 0 and math.isclose(p["valid_interval_seconds"], span)
                and all(number(r.get("working_set_bytes")) for r in selected)):
            change = (selected[-1]["working_set_bytes"] - selected[0]["working_set_bytes"]) / 2**20
            p["rss_change_mib"] = change
            p["rss_change_mib_per_hour"] = change * 3600 / span
        for counter in p["counters"].values():
            seconds = counter["covered_seconds"]
            if seconds:
                counter["per_hour"] = counter["delta"] * 3600 / seconds
            else:
                counter["delta"] = None
        p["measurement_coverage"] = {
            name: {"covered_seconds": seconds, "fraction": seconds / span if span > 0 else None}
            for name, seconds in p["measurement_coverage"].items()
        }
        for name, counter in p["counters"].items():
            p["measurement_coverage"][name] = {
                "covered_seconds": counter["covered_seconds"],
                "fraction": counter["covered_seconds"] / span if span > 0 else None,
            }
    return phases, issues


def memory_fit(rows):
    """OLS slope of private memory (MiB/h) over baseline hours 12-24, with a 95% CI.

    Hours count from the first baseline sample. Samples from another process
    identity are refused rather than fitted across a restart.
    """
    f = MEMORY_FIT
    baseline = [r for r in rows if r["phase"] == "baseline"]
    fit = {"series": f["field"], "from_hour": f["from_hour"], "to_hour": f["to_hour"],
           "bar_upper_ci_mib_per_hour": f["bar_mib_per_hour"], "samples": 0,
           "slope_mib_per_hour": None, "standard_error": None, "ci95_mib_per_hour": None,
           "window_complete": False, "meets_bar": None, "refused": None}
    peaks = [r[f["field"]] for r in rows if number(r.get(f["field"]))]
    fit["peak_mib"] = max(peaks) / 2**20 if peaks else None
    if not baseline:
        fit["refused"] = "no_baseline"
        return fit
    t0 = baseline[0]["elapsed_seconds"]
    points = [((r["elapsed_seconds"] - t0) / 3600, r) for r in baseline]
    window = [(h, r) for h, r in points if f["from_hour"] <= h <= f["to_hour"]]
    # A failed metrics read lacks the start time, so compare it only where present.
    processes = {r["process_id"] for _, r in window}
    identities = {r["process_identity"] for _, r in window if r.get("process_identity") is not None}
    starts = {identity(r)[1] for _, r in window if usable(r)}
    if len(processes) > 1 or len(identities) > 1 or len(starts) > 1:
        fit["refused"] = "identity_change"
        return fit
    xy = [(h, r[f["field"]] / 2**20) for h, r in window if number(r.get(f["field"]))]
    return ols_fit(fit, xy, f["from_hour"], f["to_hour"])


def ols_fit(fit, xy, from_hour, to_hour):
    """The memory gate's OLS slope and 95% CI over (hour, MiB) points in from..to, into `fit`.
    `meets_bar` is set only for a window covered end to end, never for a refused fit."""
    f = MEMORY_FIT
    fit["samples"] = n = len(xy)
    # Covered end to end: no gap longer than the report's gap limit between
    # fitted samples, nor between either end of the window and its nearest sample.
    edges = [from_hour] + [x for x, _ in xy] + [to_hour]
    fit["max_gap_seconds"] = max((b - a) * 3600 for a, b in zip(edges, edges[1:]))
    fit["window_complete"] = bool(xy) and fit["max_gap_seconds"] <= f["max_gap_seconds"]
    if n < f["min_samples"]:
        fit["refused"] = "too_few_samples"
        return fit
    mx = sum(x for x, _ in xy) / n
    my = sum(y for _, y in xy) / n
    sxx = sum((x - mx) ** 2 for x, _ in xy)
    if sxx == 0:
        fit["refused"] = "no_time_spread"
        return fit
    slope = sum((x - mx) * (y - my) for x, y in xy) / sxx
    residual = sum((y - my - slope * (x - mx)) ** 2 for x, y in xy)
    se = math.sqrt(residual / (n - 2) / sxx)
    # n >= 30, so the normal quantile stands in for Student's t.
    ci = [slope - 1.96 * se, slope + 1.96 * se]
    fit.update(slope_mib_per_hour=slope, standard_error=se, ci95_mib_per_hour=ci)
    if fit["window_complete"]:
        fit["meets_bar"] = ci[1] <= f["bar_mib_per_hour"]
    else:
        fit["provisional"] = True  # a fit over an incomplete window is never a verdict
    return fit


def measured_window_fit(points, ws_seconds, hours=24, hour_seconds=3600.0, tail_hours=0):
    """Round 1's memory statistic (revised path to 100, §5.2 item 6 and §6.4): the `anon`
    slope over measured-window hours 12-24, `ws + 12 h` to `ws + 24 h`, not from the first
    baseline sample. `points` are (elapsed seconds, anon bytes or None) from one process;
    a missing `anon` anywhere in the fitted span refuses the fit, so `meets_bar` stays unset
    (not judged, never a pass). A rehearsal's shorter window fits its second half. With
    `tail_hours`, a qualification run's (X-cr-balanced-rate), the fit goes on to the tail's end."""
    f = MEMORY_FIT
    # Real hours from ws, so the slope is per hour and the gap limit in seconds holds
    # for a rehearsal's shorter hour too.
    lo, hi = hours / 2 * hour_seconds / 3600, (hours + tail_hours) * hour_seconds / 3600
    fit = {"series": "anon", "from_hour": lo, "to_hour": hi, "clock": "ws",
           "bar_upper_ci_mib_per_hour": f["bar_mib_per_hour"], "samples": 0,
           "slope_mib_per_hour": None, "standard_error": None, "ci95_mib_per_hour": None,
           "window_complete": False, "meets_bar": None, "refused": None}
    span = [((e - ws_seconds) / 3600, v) for e, v in points if lo <= (e - ws_seconds) / 3600 <= hi]
    if not span:
        fit["refused"] = "no_samples_in_window"
        return fit
    if any(not number(v) for _, v in span):
        fit["refused"] = "anon_missing"
        return fit
    return ols_fit(fit, [(h, v / 2**20) for h, v in span], lo, hi)


def commit_slope(window):
    """OLS slope of private MiB per 1,000 search commits over a memory window.

    `window` is [(hours, row)]. Informational. Rows from snapshots without the
    commit counter (older binaries) are skipped; with none, the reason is "absent".
    """
    field = MEMORY_FIT["field"]
    pts = [(r["search"]["commits"] / 1000, r[field] / 2**20) for _, r in window
           if number(r.get(field)) and "commits" in r.get("search", {})]
    out = {"commit_samples": len(pts), "commits_reason": None,
           "mib_per_1000_commits": None, "mib_per_1000_commits_ci95": None}
    if not pts:
        out["commits_reason"] = "absent"
    elif any(b[0] < a[0] for a, b in zip(pts, pts[1:])):
        out["commits_reason"] = "counter_reset"
    elif len(pts) < MEMORY_FIT["min_samples"]:
        out["commits_reason"] = "too_few_samples"
    else:
        n = len(pts)
        mx, my = sum(x for x, _ in pts) / n, sum(y for _, y in pts) / n
        sxx = sum((x - mx) ** 2 for x, _ in pts)
        if sxx == 0:
            out["commits_reason"] = "no_spread"
            return out
        c = sum((x - mx) * (y - my) for x, y in pts) / sxx
        se = math.sqrt(sum((y - my - c * (x - mx)) ** 2 for x, y in pts) / (n - 2) / sxx)
        out.update(mib_per_1000_commits=c, mib_per_1000_commits_ci95=[c - 1.96 * se, c + 1.96 * se])
    return out


def search_summary(rows):
    """Baseline commits and the mmap-cache gauge per index (first, last, max), or None per part."""
    seen = [r["search"] for r in rows if r["phase"] == "baseline" and usable(r) and r.get("search")]
    commits = [s["commits"] for s in seen if "commits" in s]
    gauge = {}
    for s in seen:
        for index, value in s.get("mmap_cache", {}).items():
            gauge.setdefault(index, []).append(value)
    return {
        "commits": {"first": commits[0], "last": commits[-1]} if commits else None,
        "mmap_cache_entries": {i: {"first": v[0], "last": v[-1], "max": max(v), "samples": len(v)}
                               for i, v in sorted(gauge.items())} or None,
    }


def level_and_slope(points, present, scale):
    """A gauge's level and OLS slope per hour over a window of (hours, value) points.

    `present` says whether the gauge appears in any baseline snapshot: if not, it is
    "absent" (an older binary, or another OS), never a zero. Values are divided by
    `scale` (2**20 for bytes, so MiB and MiB/h).
    """
    if not present:
        return {"status": "absent"}
    if not points:
        return {"status": "no_window_samples"}
    ys = [v / scale for _, v in points]
    out = {"status": "ok", "samples": len(points), "first": ys[0], "last": ys[-1], "max": max(ys),
           "slope_per_hour": None, "slope_reason": None}
    n = len(points)
    if n < 3:
        out["slope_reason"] = "too_few_samples"
        return out
    mx, my = sum(h for h, _ in points) / n, sum(ys) / n
    sxx = sum((h - mx) ** 2 for h, _ in points)
    if sxx == 0:
        out["slope_reason"] = "no_time_spread"
        return out
    out["slope_per_hour"] = sum((h - mx) * (y - my) for (h, _), y in zip(points, ys)) / sxx
    return out


# The build's target triple, as GET /api/v1/system reports it (`build.target`).
TARGET = re.compile(r"[a-z0-9_]{1,16}(?:-[a-z0-9_.]{1,24}){1,4}")
C_ALLOCATORS = ("mimalloc", "libc")


def c_allocator(run, override=None):
    """Who serves C's malloc (SQLite, zstd), and how that's known.

    X-mimalloc-override: musl Linux builds link mimalloc's `override`, so
    mimalloc's committed bytes already hold SQLite's; every other build's C
    code allocates from the C library, outside them (docs/metrics.md, "Memory
    attribution"). Decided from the target the collector recorded, never
    guessed: without one it's unknown. The operator can state it instead
    (`--c-allocator`), for a musl build made before the override (main before
    #448), which the target alone can't tell apart.
    """
    target = run.get("build_target")
    target = target if isinstance(target, str) and TARGET.fullmatch(target) else None
    if override is not None:
        if override not in C_ALLOCATORS:
            raise ValueError("Unknown C allocator")
        return {"build_target": target, "c_allocator": override, "c_allocator_source": "operator"}
    if target is None:
        return {"build_target": None, "c_allocator": None, "c_allocator_source": None}
    musl = "-linux-musl" in target
    return {"build_target": target, "c_allocator": "mimalloc" if musl else "libc",
            "c_allocator_source": "build_target"}


def memory_attribution(rows, allocator=None):
    """Informational only, not part of the gate: where the anonymous memory is.

    Over the gate's window (baseline hours 12-24), each X-mem-gauges series as a
    level (first, last, max) and an OLS slope per hour, the per-index segment
    count likewise, and "other heap": RssAnon minus mimalloc's committed bytes.
    Where C's malloc is the C library's (`c_allocator`), SQLite's own count is
    subtracted too, when every window point has it, since it sits outside
    mimalloc there; where it's mimalloc, SQLite is already inside mimalloc's
    bytes; where it's unknown, nothing more is subtracted and the label says
    so. That approximates the C allocations other than SQLite's (zstd, musl
    itself), but it also holds thread stacks, other anonymous mappings and THP
    fill-in of mimalloc's arenas, so read it with AnonHugePages; it's no bound
    either way. A restart inside the window refuses the section, by the gate's
    own identity check.
    """
    f = MEMORY_FIT
    allocator = allocator or c_allocator({})
    out = {"informational": True, "from_hour": f["from_hour"], "to_hour": f["to_hour"],
           "refused": None, "series": {}, "other_heap": {"status": "absent"},
           "other_heap_excludes_sqlite": None, **allocator, "segments": {}}
    every = [r for r in rows if r["phase"] == "baseline"]
    baseline = [r for r in every if usable(r)]
    if not baseline:
        out["refused"] = "no_baseline"
        return out
    t0 = every[0]["elapsed_seconds"]
    span = [((r["elapsed_seconds"] - t0) / 3600, r) for r in every]
    span = [(h, r) for h, r in span if f["from_hour"] <= h <= f["to_hour"]]
    # The same three checks as memory_fit, over the same rows: every baseline row
    # in the window counts for the process and its identity (a failed metrics read
    # still names its process), and only usable rows for the start time.
    processes = {r["process_id"] for _, r in span}
    identities = {r["process_identity"] for _, r in span if r.get("process_identity") is not None}
    starts = {identity(r)[1] for _, r in span if usable(r)}
    if len(processes) > 1 or len(identities) > 1 or len(starts) > 1:
        out["refused"] = "identity_change"
        return out
    window = [(h, r) for h, r in span if usable(r)]
    mem_seen = {name for r in baseline for name in r.get("memory", {})}
    seg_seen = {i for r in baseline for i in r.get("search", {}).get("segments", {})}
    for name in MEMORY_GAUGES:
        pts = [(h, r["memory"][name]) for h, r in window if name in r.get("memory", {})]
        out["series"][name] = level_and_slope(pts, name in mem_seen, 2**20)
    for index in SEGMENT_INDEXES:
        pts = [(h, r["search"]["segments"][index]) for h, r in window
               if index in r.get("search", {}).get("segments", {})]
        out["segments"][index] = level_and_slope(pts, index in seg_seen, 1)
    need = ("mem_rss_anon_bytes", "mem_mimalloc_committed_bytes")
    if all(n in mem_seen for n in need):
        both = [(h, r["memory"]) for h, r in window if all(n in r.get("memory", {}) for n in need)]
        # SQLite is subtracted from every point or from none, so a window where
        # it appears part-way doesn't put a step into the slope; and only where
        # it's outside mimalloc, or it would be subtracted twice.
        excludes = (allocator["c_allocator"] == "libc" and bool(both)
                    and all("mem_sqlite_bytes" in m for _, m in both))
        pts = [(h, m["mem_rss_anon_bytes"] - m["mem_mimalloc_committed_bytes"]
                - (m["mem_sqlite_bytes"] if excludes else 0)) for h, m in both]
        out["other_heap"] = level_and_slope(pts, True, 2**20)
        out["other_heap_excludes_sqlite"] = excludes if both else None
    return out


def memory_context(rows):
    """Informational only, not part of the gate: private memory against stored torrents.

    Same baseline hours 12-24 window as `memory_fit`. Reports the OLS slope per
    1,000 stored torrents, the store growth, the private slope that growth alone
    would explain, and a two-variable fit private ~ a + b*hours + c*stored.
    Absent stored-torrent data is reported as unavailable, never invented.
    """
    f = MEMORY_FIT
    out = {"informational": True, "available": False, "reason": None, "samples": 0,
           "mib_per_1000_stored": None, "mib_per_1000_stored_ci95": None,
           "stored_per_hour": None, "explained_slope_mib_per_hour": None,
           "time_only_slope_mib_per_hour": None, "time_only_ci95_mib_per_hour": None,
           "stored_coefficient_mib_per_1000": None, "two_variable_reason": None,
           "mib_per_1000_commits": None, "mib_per_1000_commits_ci95": None,
           "commit_samples": 0, "commits_reason": "absent"}
    baseline = [r for r in rows if r["phase"] == "baseline"]
    if not baseline:
        out["reason"] = "no_baseline"
        return out
    t0 = baseline[0]["elapsed_seconds"]
    window = [((r["elapsed_seconds"] - t0) / 3600, r) for r in baseline]
    window = [(h, r) for h, r in window if f["from_hour"] <= h <= f["to_hour"]]
    # Same identity check as the gate, over every row in the window.
    if (len({r["process_id"] for _, r in window}) > 1
            or len({r["process_identity"] for _, r in window if r.get("process_identity") is not None}) > 1
            or len({identity(r)[1] for _, r in window if usable(r)}) > 1):
        out["reason"] = "identity_change"
        return out
    out.update(commit_slope(window))
    pts = [(h, r["values"]["writer_stored_total"] / 1000, r[f["field"]] / 2**20)
           for h, r in window if number(r.get(f["field"])) and number(r["values"].get("writer_stored_total"))]
    return stored_fit(out, pts)


def stored_fit(out, pts):
    """Memory against stored torrents over (hour, thousands stored, MiB) points, into `out`:
    alone, and with the hours beside them."""
    f = MEMORY_FIT
    out["samples"] = n = len(pts)
    if not pts:
        out["reason"] = "no_stored_torrent_data"
        return out
    if any(b[1] < a[1] for a, b in zip(pts, pts[1:])):
        out["reason"] = "counter_reset"
        return out
    if n < f["min_samples"]:
        out["reason"] = "too_few_samples"
        return out
    hs, ss, ys = [p[0] for p in pts], [p[1] for p in pts], [p[2] for p in pts]
    # n >= 30, so the normal quantile stands in for Student's t.
    mh, ms, my = sum(hs) / n, sum(ss) / n, sum(ys) / n
    shh = sum((h - mh) ** 2 for h in hs)
    sss = sum((x - ms) ** 2 for x in ss)
    shs = sum((h - mh) * (x - ms) for h, x in zip(hs, ss))
    shy = sum((h - mh) * (y - my) for h, y in zip(hs, ys))
    ssy = sum((x - ms) * (y - my) for x, y in zip(ss, ys))
    if shh == 0 or sss == 0:
        out["reason"] = "no_spread"
        return out
    out["available"] = True
    # Memory against stored torrents alone.
    c1 = ssy / sss
    se1 = math.sqrt(sum((y - my - c1 * (x - ms)) ** 2 for x, y in zip(ss, ys)) / (n - 2) / sss)
    out["mib_per_1000_stored"] = c1
    out["mib_per_1000_stored_ci95"] = [c1 - 1.96 * se1, c1 + 1.96 * se1]
    growth = shs / shh * 1000
    out["stored_per_hour"] = growth
    # Two variables: centred normal equations, 2x2.
    det = shh * sss - shs ** 2
    # Tolerance: squared correlation within 1e-9 of 1 is treated as collinear.
    if det <= 1e-9 * shh * sss:
        out["two_variable_reason"] = "regressors_collinear"
        out["explained_slope_mib_per_hour"] = c1 * growth / 1000
        return out
    b = (shy * sss - ssy * shs) / det
    c = (ssy * shh - shy * shs) / det
    resid = sum((y - my - b * (h - mh) - c * (x - ms)) ** 2 for h, x, y in zip(hs, ss, ys))
    se_b = math.sqrt(resid / (n - 3) * sss / det)
    out.update(time_only_slope_mib_per_hour=b,
               time_only_ci95_mib_per_hour=[b - 1.96 * se_b, b + 1.96 * se_b],
               stored_coefficient_mib_per_1000=c,
               explained_slope_mib_per_hour=c * growth / 1000)
    return out


def windows_checks(root, rows, result, run):
    """The 1.0 Windows soak checks beside the memory rule (M8-WIN-1, plan OQ3):
    no service restart, upgrade from the last release, clean uninstall. Each is
    pass, fail or absent (the evidence predates the field); none touches MEMORY_FIT."""
    checks = {}
    seen = {(r["service_pid"], json.dumps(r.get("service_start_ticks"), sort_keys=True)) for r in rows
            if number(r.get("service_pid"))}  # json.dumps: a list in the file stays hashable
    starts = {r["values"]["start_time_seconds"] for r in rows
              if r.get("service_pid") is not None and number(r["values"].get("start_time_seconds"))}
    service_mode = bool(seen) or (run.get("settings") or {}).get("service_mode") is True
    if not service_mode:
        checks["service_restart"] = ("absent", "no service identity in the samples")
    else:
        # A restart ends the collector's loop before another sample, so the samples alone
        # can't prove none happened: the run must also have ended by completing its window.
        done = (bool(rows) and result is not None and result.get("service_detached") is True
                and result.get("reason") == "baseline_window_complete"
                and result.get("samples") == len(rows) and result.get("finalization_complete") is True)
        missing = sum(1 for r in rows if not number(r.get("service_pid")))
        problems = []
        if len(seen) > 1 or len(starts) > 1:
            problems.append(f"{len(seen)} service process identities, {len(starts)} start times")
        if not done:
            problems.append("run did not complete its window with the service attached")
        if missing:
            problems.append(f"{missing} samples without a service identity")
        checks["service_restart"] = (("fail", "; ".join(problems)) if problems else
                                     ("pass", f"one service process across {len(rows)} samples, window complete"))
    seen_hashes = {r["image_sha256"] for r in rows if isinstance(r.get("image_sha256"), str)}
    bound = run.get("service_image_sha256")
    if not isinstance(bound, str):
        bound = None  # a list or number can't match a hash; it fails below
    if not service_mode:
        checks["build_binding"] = ("absent", "not a service-mode run")
    elif not seen_hashes and bound is None:
        checks["build_binding"] = ("fail", "no service binary hash recorded")
    else:
        bad = []
        if seen_hashes != {bound}:
            bad.append(f"{len(seen_hashes)} sample hashes, attach hash "
                       + ("matches" if bound in seen_hashes else "differs"))
        if sum(1 for r in rows if not isinstance(r.get("image_sha256"), str)):
            bad.append("samples without a hash")
        checks["build_binding"] = (("fail", "; ".join(bad)) if bad else
                                   ("pass", "service binary hash unchanged at every sample"))
    life, unreadable = {}, False
    try:
        life = read_json(root / "lifecycle.json") if (root / "lifecycle.json").exists() else {}
    except (ValueError, OSError):
        checks["upgrade"] = checks["uninstall"] = ("fail", "lifecycle.json is unreadable")
        unreadable = True
    up = life.get("upgrade")
    if unreadable:
        pass
    elif not isinstance(up, dict):
        checks["upgrade"] = ("absent", "no upgrade record")
    else:
        old, new = up.get("from_version"), up.get("to_version")
        before, after = up.get("torrents_before"), up.get("torrents_after")
        # The versions are information (--version prints the base version, so an RC and the
        # release look alike); the binary hash is the proof the service changed.
        ok = (isinstance(old, str) and isinstance(new, str) and up.get("service_running") is True
              and up.get("service_restarted") is True and up.get("image_matches_installed") is True
              and isinstance(up.get("from_image_sha256"), str) and bound is not None
              and up.get("from_image_sha256") != up.get("to_image_sha256") == bound
              and up.get("data_present") is True and number(before) and number(after)
              and before > 0 and after >= before)
        checks["upgrade"] = ("pass" if ok else "fail",
                             f"{old} -> {new}, running {up.get('service_running')}, restarted "
                             f"{up.get('service_restarted')}, image matches {up.get('image_matches_installed')}, "
                             f"data present {up.get('data_present')}, torrents {before} -> {after}")
    un = life.get("uninstall")
    if unreadable:
        pass
    elif not isinstance(un, dict):
        checks["uninstall"] = ("absent", "no uninstall record")
    else:
        policy = un.get("data_policy")
        ok = (un.get("service_present") is False and un.get("program_files_present") is False
              and policy in ("kept", "removed") and un.get("data_present") is (policy == "kept"))
        checks["uninstall"] = ("pass" if ok else "fail",
                               f"service present {un.get('service_present')}, program files present "
                               f"{un.get('program_files_present')}, data {policy}, data present {un.get('data_present')}")
    return {name: {"status": s, "evidence": e} for name, (s, e) in checks.items()}


def result_state(result):
    if result is None:
        return "completion_unknown"
    if result.get("service_detached") is True:
        return "detached_service_running"
    if result.get("schema_version", 1) >= 2:
        shutdown = result.get("shutdown")
        return "stopped" if isinstance(shutdown, dict) and shutdown.get("exit_confirmed") is True else "completion_unknown"
    # Legacy collectors confirmed these exit modes; malformed values aren't proof.
    mode = result.get("stop_mode", "")
    return "stopped" if re.fullmatch(r"(?:already_)?exited_-?\d+", str(mode)) else "completion_unknown"


def clean_shutdown(result):
    if result is None or result.get("service_detached") is True:
        return None  # a service is left running by design; the restart check covers it
    if result_state(result) != "stopped":
        return False
    if result.get("schema_version", 1) == 1:
        return result.get("stop_mode") in ("exited_0", "already_exited_0")
    shutdown = result["shutdown"]
    return (result.get("stop_mode") == "exited_0"
            and shutdown.get("exit_code") == 0
            and shutdown.get("signal_delivered") is True
            and not shutdown.get("errors"))


def disk_summary(root, issues):
    path = root / "disk.jsonl"
    if not path.exists():
        return None
    summary = {"observations": 0, "read_failure_observations": 0, "minimum_free_bytes": None, "max_redirected_log_bytes": None, "hourly": {}}
    try:
        with path.open(encoding="utf-8-sig") as stream:
            for line in stream:
                try:
                    row = json.loads(line)
                    if not isinstance(row, dict):
                        raise ValueError("Disk row")
                    volumes = row.get("volumes", [])
                    if not isinstance(volumes, list):
                        raise ValueError("Disk volumes")
                    for volume in volumes:
                        free = volume.get("free_bytes") if isinstance(volume, dict) else None
                        if number(free):
                            old = summary["minimum_free_bytes"]
                            summary["minimum_free_bytes"] = free if old is None else min(old, free)
                    size = row.get("redirected_log_bytes")
                    if number(size):
                        summary["max_redirected_log_bytes"] = max(summary["max_redirected_log_bytes"] or 0, size)
                    elapsed = row.get("elapsed_seconds")
                    if number(elapsed):
                        hour = str(int(elapsed // 3600))
                        bucket = summary["hourly"].setdefault(hour, {
                            "observations": 0, "read_failure_observations": 0,
                            "minimum_free_bytes": None, "max_redirected_log_bytes": None})
                        bucket["observations"] += 1
                        bucket["read_failure_observations"] += bool(row.get("read_failures"))
                        frees = [v["free_bytes"] for v in volumes
                                 if isinstance(v, dict) and number(v.get("free_bytes"))]
                        if frees:
                            old = bucket["minimum_free_bytes"]
                            bucket["minimum_free_bytes"] = min(frees) if old is None else min(old, *frees)
                        if number(size):
                            bucket["max_redirected_log_bytes"] = max(bucket["max_redirected_log_bytes"] or 0, size)
                    summary["read_failure_observations"] += bool(row.get("read_failures"))
                    summary["observations"] += 1
                except (ValueError, TypeError, RecursionError):
                    issues["invalid_disk_observations"] += 1
    except OSError:
        issues["unreadable_disk_observations"] += 1
    return summary


# Baseline coverage each leg must measure before its run can be gate evidence.
GATE_HOURS = {"main": 24, "gluetun": 2}


def run_identity(run):
    """Which kind of run this is, from run.json alone. A field the collector
    didn't record is None, never guessed."""
    settings = run.get("settings", {})
    leg = settings.get("leg")
    rehearsal = settings.get("rehearsal")
    hours = settings.get("baseline_hours")
    intensity = settings.get("intensity")
    if "python" in run or settings.get("mode") in ("docker", "native"):
        collector = "linux"
    elif "common_sha256" in run or str(run.get("os", "")).startswith("Microsoft Windows"):
        collector = "windows"
    else:
        collector = None
    return {
        "leg": leg if leg in GATE_HOURS else None,
        "rehearsal": rehearsal if isinstance(rehearsal, bool) else None,
        "baseline_required_hours": hours if number(hours) else None,
        "intensity": intensity.lower() if isinstance(intensity, str) and intensity.lower() in OUTSTANDING_RPCS else None,
        "collector": collector,
    }


def gate_verdict(identity_, covered_seconds):
    """Informational only: whether this run could count as release-gate
    evidence. It changes no pass/fail computation."""
    reasons = []
    if identity_["rehearsal"] is None:
        reasons.append("rehearsal_not_recorded")
    elif identity_["rehearsal"]:
        reasons.append("rehearsal")
    leg = identity_["leg"]
    if leg is None:
        reasons.append("leg_not_recorded")
    elif covered_seconds < GATE_HOURS[leg] * 3600:
        reasons.append("coverage_below_required")
    if identity_["intensity"] is None:
        reasons.append("intensity_not_recorded")
    return not reasons, reasons


SCREEN_THRESHOLDS = Path(__file__).resolve().parent.parent / "screen-thresholds.json"


def screen_thresholds(root, run, current):
    """The thresholds the screen judges by: the run's frozen copy when the collector
    recorded one (and its hash still matches), else `current` (the checked-in file).
    Returns (provenance, config or None, reason when None)."""
    digest = lambda data: hashlib.sha256(data).hexdigest()
    now = current.read_bytes() if current is not None and current.is_file() else None
    out = {"source": None, "sha256": None, "recorded_sha256": None, "changed_since_start": None}
    recorded = run.get("screen_thresholds_sha256")
    if recorded is not None and not (isinstance(recorded, str) and re.fullmatch(r"[0-9a-f]{64}", recorded)):
        return out, None, "thresholds_hash_invalid"
    if recorded is not None:
        out["recorded_sha256"] = recorded
        copy = root / "screen-thresholds.json"
        data = copy.read_bytes() if copy.is_file() else None
        if data is None:
            return out, None, "thresholds_missing"
        if digest(data) != recorded:
            return out, None, "thresholds_modified"
        out["source"] = "frozen_with_run"
        out["changed_since_start"] = None if now is None else digest(now) != recorded
    elif now is not None:
        data, out["source"] = now, "analyzer_not_frozen"
    else:
        return out, None, "no_thresholds"
    out["sha256"] = digest(data)
    try:
        return out, screen_config(json.loads(data.decode("utf-8"))), None
    except (ValueError, UnicodeDecodeError, RecursionError):
        return out, None, "invalid_thresholds"


def screen_report(root, run, rows, current=SCREEN_THRESHOLDS):
    """X-soak-screen, apart from the gate: baseline hours 3, 6 and 12. Any error
    in it is the screen's own (`not_available(screen_error)`), never the report's."""
    try:
        result = screen_evaluate(root, run, rows, current)
        json.dumps(result, allow_nan=False)  # what the CLI writes: fail here, inside the screen
        return result
    except Exception:  # noqa: BLE001: whatever the evidence holds, the gate report stands
        line = {"status": "not_available", "line": "not_available(screen_error)"}
        return {"informational": True, "never_a_pass": True, "thresholds": {
                    "source": None, "sha256": None, "recorded_sha256": None, "changed_since_start": None},
                "overall": line,
                "checkpoints": [screen_line({"hour": h, "status": "not_available", "reason": "screen_error",
                                             "counters": {}}) for h in (3, 6, 12)]}


def screen_evaluate(root, run, rows, current):
    provenance, config, reason = screen_thresholds(root, run, current)
    baseline = [r for r in rows if r["phase"] == "baseline"]
    hours = [3, 6, 12]
    if config is None or not baseline:
        reason = reason or "no_baseline"
        checkpoints = [screen_line({"hour": h, "status": "not_available", "reason": reason, "counters": {}})
                       for h in hours]
    else:
        t0 = baseline[0]["elapsed_seconds"]
        timed = [((r["elapsed_seconds"] - t0) / 3600, r) for r in baseline]
        points = [(h, screen_inputs(r["values"], r.get("screen_text", ""))) for h, r in timed if usable(r)]
        checkpoints = []
        for hour in hours:
            # The gate's identity check, over the rows up to this checkpoint.
            upto = [r for h, r in timed if h <= hour]
            ids = ({r["process_id"] for r in upto}, {r.get("process_identity") for r in upto},
                   {identity(r)[1] for r in upto if usable(r)})
            if any(len(i) > 1 for i in ids):
                checkpoints.append(screen_line({"hour": hour, "status": "not_available",
                                                "reason": "identity_change", "counters": {}}))
            else:
                checkpoints.append(screen_checkpoint(points, timed[-1][0], hour, config))
    return {"informational": True, "never_a_pass": True, "thresholds": provenance,
            "overall": screen_overall(checkpoints), "checkpoints": checkpoints}


def screen_markdown(screen):
    t = screen["thresholds"]
    frozen = {"frozen_with_run": "frozen with the run", "analyzer_not_frozen":
              "the checked-in file: this run recorded none, so they aren't frozen", None: "none usable"}[t["source"]]
    out = ["", "## Screen (early warning, never a pass)", "",
           f"screen: {screen['overall']['line']}", ""]
    out += [f"- Baseline hour {c['hour']}: {c['line']}" for c in screen["checkpoints"]]
    out += ["", f"Thresholds: {frozen}" + (f", sha256 `{t['sha256']}`" if t["sha256"] else "") + "."]
    if t["changed_since_start"]:
        out.append("The checked-in thresholds file has changed since this run started; the frozen copy is used.")
    out += ["", "A trip means stop and investigate; the owner stops the run. ok never means the gate passed: "
            "the memory gate above is the only verdict."]
    return out


def analyze(root, max_gap=90, now=None, intensity=None, allocator=None, screen=True,
            screen_current=SCREEN_THRESHOLDS):
    run = read_json(root / "run.json")
    if not isinstance(run.get("settings", {}), dict):
        raise ValueError("Invalid run settings")
    # Read termination first: a newly completed run during this read is still
    # conservatively presented as completion unknown, never prematurely done.
    result_path = root / "result.json"
    issues = Counter()
    intensity = run_intensity(run, intensity, issues)
    try:
        result = read_json(result_path) if result_path.exists() else None
        if result is not None and not isinstance(result.get("reason"), str):
            raise ValueError("Invalid termination reason")
        if result is not None and (type(result.get("schema_version", 1)) is not int
                                   or result.get("schema_version", 1) not in (1, 2)):
            raise ValueError("Unsupported result schema")
    except (ValueError, OSError):
        result = None
        issues["invalid_result"] += 1
    if result is not None and result.get("schema_version", 1) >= 2:
        if result.get("finalization_complete") is not True:
            issues["finalization_incomplete"] += 1
        if result.get("publication_failures"):
            issues["publication_failures"] += 1
    rows = load_rows(root, issues, screen)
    phases, intervals = summarize(rows, max_gap, intensity)
    issues.update(intervals)
    hours = run.get("settings", {}).get("baseline_hours", 24)
    if not number(hours) or hours == 0:
        raise ValueError("Invalid configured baseline duration")
    baseline = phases["baseline"]
    if baseline["samples"] == 0:
        status = "not_started"
    elif result is None:
        status = "completion_unknown"
    elif result.get("reason") != "baseline_window_complete":
        status = "interrupted" if result_state(result) == "stopped" else "interruption_exit_unknown"
    else:
        status = "collector_window_complete_review_required"
    if result is not None and result.get("samples") != len(rows):
        issues["result_sample_count_mismatch"] += 1
    if (status == "collector_window_complete_review_required"
            and baseline["observed_span_seconds"] < hours * 3600):
        issues["baseline_evidence_short"] += 1
    if not rows:
        issues["no_samples"] += 1
    # Only known scalar provenance is exported, never settings, paths or logs.
    provenance = {k: run.get(k) for k in ("commit", "sha256", "collector_sha256")
                  if re.fullmatch(r"[0-9a-fA-F]{7,64}", str(run.get(k, "")))}
    reason = result.get("reason") if result else None
    if reason is not None and reason not in STOP_REASONS:
        reason = "process_exited" if str(reason).startswith("process_exited_") else "unknown"
    core_coverage = {name: baseline["measurement_coverage"][name]["fraction"]
                     for name in CORE_COUNTERS + GAUGES}
    run_info = run_identity(run)
    malloc = c_allocator(run, allocator)
    fit = memory_fit(rows)
    evidence, reasons = gate_verdict(run_info, baseline["valid_interval_seconds"])
    run_info.update(baseline_measured_hours=baseline["valid_interval_seconds"] / 3600,
                    gate_evidence=evidence, gate_evidence_reasons=reasons)
    report = {
        "run": run_info,
        "schema_version": 2, "provenance": provenance, "intensity": intensity,
        "other_lookup_slots": other_slots(rows, intensity),
        "run_state": result_state(result),
        "observation_state": freshness(rows, now or datetime.now(timezone.utc)),
        "disk": disk_summary(root, issues),
        "baseline_coverage_fraction": baseline["valid_interval_seconds"] / (hours * 3600),
        "collection_quality": {
            "required_coverage_fraction": 0.99, "maximum_allowed_gap_seconds": 180,
            "full_duration_observed": baseline["observed_span_seconds"] >= hours * 3600,
            "core_coverage": core_coverage,
            "core_coverage_sufficient": all(v is not None and v >= 0.99 for v in core_coverage.values()),
            "gap_limit_met": baseline["samples"] > 1 and baseline["maximum_gap_seconds"] <= 180,
        },
        "baseline_status": status, "baseline_required_hours": hours,
        "memory_fit": fit,
        "windows_checks": windows_checks(root, rows, result, run),
        "memory_context": memory_context(rows),
        "search": search_summary(rows),
        "memory_attribution": memory_attribution(rows, malloc),
        "collector_completed_window": bool(result and result.get("reason") == "baseline_window_complete"),
        "stop_reason": reason,
        "clean_shutdown": clean_shutdown(result),
        "max_gap_seconds": max_gap, "issues": dict(sorted((k, v) for k, v in issues.items() if v)), "phases": phases,
        "limitations": [
            "Review evidence; this report never declares soak acceptance or a performance improvement.",
            "Rates use adjacent same-phase, same-process samples within the gap limit; coverage is per counter.",
            "Health failures remain counted and do not remove valid metric intervals or unsuccessful work.",
            "Counter resets or changed label sets invalidate that counter interval; absent data is unknown.",
            "Stored torrents are not verified searchable yield; no cohort latency or kernel-drop proof is available.",
            "Capacity equality is backpressure; over-capacity observations require review.",
            "RSS change is first-to-last within a continuous phase, not evidence of a leak.",
            "The memory fit is plain OLS on samples that are not independent; it applies the owner's bar as stated, and a pass is still reviewed.",
            "Final shutdown metrics have no monotonic sample timestamp and are excluded from rates.",
        ],
    }
    if screen:  # its own key, added last: nothing above reads it
        report["screen"] = screen_report(root, run, rows, screen_current)
    return report


ATTRIBUTION_LABELS = {
    "mem_rss_anon_bytes": "RssAnon", "mem_rss_file_bytes": "RssFile",
    "mem_anon_huge_bytes": "AnonHugePages", "mem_mimalloc_committed_bytes": "mimalloc committed",
    "mem_mimalloc_peak_committed_bytes": "mimalloc peak committed",
    "mem_sqlite_bytes": "SQLite", "mem_sqlite_highwater_bytes": "SQLite high-water",
}


def attribution_markdown(attr):
    """The memory attribution table (X-mem-gauges); informational."""
    if not attr:
        return []
    out = ["", f"Memory attribution (informational; baseline hours {attr['from_hour']:g}-{attr['to_hour']:g}):", ""]
    if attr["refused"]:
        out += [f"Not shown: {attr['refused']}."]
        return out

    def cell(v):
        return "unknown" if v is None else f"{v:,.2f}"

    def row(label, g, unit):
        if g["status"] != "ok":
            return f"| {label} | {g['status'].replace('_', ' ')} | | | | |"
        slope = cell(g["slope_per_hour"]) if g["slope_per_hour"] is not None else g["slope_reason"].replace("_", " ")
        return f"| {label} ({unit}) | {cell(g['first'])} | {cell(g['last'])} | {cell(g['max'])} | {slope} | {g['samples']} |"
    out += ["| Series | First | Last | Max | Slope per hour | Samples |",
            "| --- | ---: | ---: | ---: | ---: | ---: |"]
    out += [row(ATTRIBUTION_LABELS[name], g, "MiB") for name, g in attr["series"].items()]
    out.append(row(other_heap_label(attr), attr["other_heap"], "MiB"))
    out += [row(f"Segments, {index}", g, "count") for index, g in attr["segments"].items()]
    # After the last row: a line inside the table would end it.
    out += ["", "Other heap is an approximation, not a bound: it also holds thread stacks, other "
            "anonymous mappings and transparent huge pages filling mimalloc's arenas, so read it "
            "with the AnonHugePages row.", "", allocator_line(attr)]
    return out


def other_heap_label(attr):
    """What the other-heap row holds, by who serves C's malloc (`c_allocator`)."""
    if attr.get("c_allocator") == "mimalloc":
        return "Other heap (outside mimalloc, which holds SQLite and zstd here): RssAnon - mimalloc"
    if attr.get("c_allocator") is None:
        return "Other heap (C allocator unknown: may include SQLite): RssAnon - mimalloc"
    if attr["other_heap_excludes_sqlite"]:
        return "Other heap (zstd, other C code): RssAnon - mimalloc - SQLite"
    return "Other heap (includes SQLite, zstd, C code): RssAnon - mimalloc"


def allocator_line(attr):
    target = attr.get("build_target")
    built = f"`{target}`" if target else "not recorded"
    if attr.get("c_allocator") is None:
        return (f"C allocator: unknown (build target {built}). In musl builds SQLite is inside mimalloc's "
                "bytes; elsewhere it's outside them. Pass `--c-allocator` if you know which.")
    source = {"operator": "stated with --c-allocator", "build_target": "from the build target"}[attr["c_allocator_source"]]
    who = {"mimalloc": "mimalloc (its `override`)", "libc": "the C library's malloc"}[attr["c_allocator"]]
    return f"C allocator: {who}, {source} (build target {built})."


def markdown(report):
    def fmt(value):
        return "unknown" if value is None else f"{value:,.2f}"
    shutdown = {None: "not recorded", True: "yes", False: "no"}[report["clean_shutdown"]]
    run = report["run"]

    def recorded(value):
        return "not recorded" if value is None else str(value).lower() if isinstance(value, bool) else str(value)
    gate = ("yes" if run["gate_evidence"] else "no: " + ", ".join(run["gate_evidence_reasons"]))
    leg = recorded(run["leg"])
    if run["leg"] == "gluetun":
        leg += " (2 h leg)"
    out = ["# CR-0 soak evidence", "", "## Run", "",
           f"- Collector: {recorded(run['collector'])}",
           f"- Leg: {leg}",
           f"- Rehearsal: {recorded(run['rehearsal'])}",
           f"- Baseline hours configured: {recorded(run['baseline_required_hours'])}",
           f"- Baseline hours measured (valid coverage): {fmt(run['baseline_measured_hours'])}",
           f"- Intensity: {recorded(run['intensity'])}",
           f"- Gate evidence: {gate}", "",
           f"Commit: `{report['provenance'].get('commit', 'unknown')}`.",
           f"Binary SHA-256: `{report['provenance'].get('sha256', 'unknown')}`.", "",
           f"Run: {report['run_state']}. Baseline: {report['baseline_status']}.", "",
           f"Intensity: {report['intensity']}.", "",
           *(line for said, most, count in report["other_lookup_slots"] for line in (
               f"**Lookup slots: the build says {said:g}, and its preset has {most}** ({count} samples). "
               f"The run is held to {min(said, most):g}.", "")),
           f"Stop reason: {report['stop_reason'] or 'not recorded'}. Clean shutdown: {shutdown}.", "",
           ("| Phase | Samples | Span (h) | Covered (h) | Health failures | Metrics failures "
            "| Peak working set (MiB) | Peak private (MiB) | RSS change (MiB/h) |"),
           "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
    for phase, p in report["phases"].items():
        out.append(f"| {phase} | {p['samples']} | {fmt(p['observed_span_seconds']/3600)} | "
                   f"{fmt(p['valid_interval_seconds']/3600)} | {p['health_failed_samples']} | "
                   f"{p['metrics_failed_samples']} | {fmt(p['rss_max_mib'])} | {fmt(p['private_max_mib'])} | "
                   f"{fmt(p['rss_change_mib_per_hour'])} |")
    fit = report["memory_fit"]
    verdict = {None: "not judged", True: "meets the bar", False: "misses the bar"}[fit["meets_bar"]]
    if fit.get("provisional"):  # no pass or fail wording over an incomplete window
        verdict = "provisional (window incomplete)"
    ci = fit["ci95_mib_per_hour"]
    out += ["", "## Memory gate", "",
            f"- Series: `{fit['series']}`, baseline hours {fit['from_hour']:g}-{fit['to_hour']:g} "
            f"({fit['samples']} samples, window complete: {str(fit['window_complete']).lower()})",
            f"- OLS slope: {fmt(fit['slope_mib_per_hour'])} MiB/h, 95% CI "
            + (f"[{ci[0]:,.2f}, {ci[1]:,.2f}]" if ci else "unknown") + " MiB/h",
            f"- Bar: upper 95% bound <= {fit['bar_upper_ci_mib_per_hour']:g} MiB/h: {verdict}"
            + (f" ({fit['refused']})" if fit["refused"] else ""),
            f"- Peak private memory: {fmt(fit['peak_mib'])} MiB"]
    ctx = report["memory_context"]
    out += ["", "## Memory context (informational, not part of the gate)", ""]
    if not ctx["available"]:
        out.append(f"- Skipped: {ctx['reason']}. No stored-torrent view is shown.")
    else:
        pair = lambda v: "unknown" if v is None else f"[{v[0]:,.3f}, {v[1]:,.3f}]"
        out += [f"- Private memory per 1,000 stored torrents: {ctx['mib_per_1000_stored']:,.3f} MiB, 95% CI "
                f"{pair(ctx['mib_per_1000_stored_ci95'])} ({ctx['samples']} samples, same hours as the gate)",
                f"- Stored-torrent growth: {fmt(ctx['stored_per_hour'])} per hour; at that per-torrent cost it "
                f"would explain {ctx['explained_slope_mib_per_hour']:,.3f} MiB/h of private slope"
                + (" (c from the two-variable fit)" if ctx["two_variable_reason"] is None
                   else " (single-variable cost; ignores any time-only growth)"),
                f"- Two-variable fit (private ~ a + b*hours + c*stored): time-only growth b = "
                f"{ctx['time_only_slope_mib_per_hour']:,.3f} MiB/h, 95% CI {pair(ctx['time_only_ci95_mib_per_hour'])}"
                if ctx["time_only_slope_mib_per_hour"] is not None else
                f"- Two-variable fit not shown: {ctx['two_variable_reason']}",
                "- A hint, not a test: samples are not independent and hours and stored torrents are correlated."]
    if ctx.get("mib_per_1000_commits") is not None:
        lo, hi = ctx["mib_per_1000_commits_ci95"]
        out.append(f"- Private memory per 1,000 search commits: {ctx['mib_per_1000_commits']:,.3f} MiB, 95% CI "
                   f"[{lo:,.3f}, {hi:,.3f}] ({ctx['commit_samples']} samples)")
    else:
        out.append(f"- Private memory per 1,000 search commits: not shown ({ctx.get('commits_reason', 'absent')})")
    search = report.get("search") or {}
    if search.get("mmap_cache_entries"):
        out += ["", "Search mmap-cache entries (live mappings kept after the latest prune):", "",
                "| Index | First | Last | Max |", "| --- | ---: | ---: | ---: |"]
        out += [f"| {i} | {g['first']:g} | {g['last']:g} | {g['max']:g} |"
                for i, g in search["mmap_cache_entries"].items()]
    else:
        out += ["", "Search mmap-cache entries: absent (the binary does not expose the gauge)."]
    out += attribution_markdown(report.get("memory_attribution"))
    out += ["", f"Observation freshness: {report['observation_state']}.",
            f"Baseline valid coverage: {report['baseline_coverage_fraction']:.2%}.",
            f"Disk summary: {json.dumps(report['disk'])}", "", "## Evidence issues", ""]
    out += [f"- {name}: {count}" for name, count in report["issues"].items() if count] or ["No collection issues detected in this snapshot."]
    for phase, p in report["phases"].items():
        if not p["samples"]:
            continue
        out += ["", f"## {phase.capitalize()}", "",
                "| Counter | Observed delta | Per hour | Covered seconds |",
                "| --- | ---: | ---: | ---: |"]
        for name, c in p["counters"].items():
            out.append(f"| {name} | {fmt(c['delta'])} | {fmt(c['per_hour'])} | {fmt(c['covered_seconds'])} |")
        for name, labels in p["breakdowns"].items():
            out += ["", f"Reason breakdown: {name}", "", "| Reason | Delta | Covered seconds |", "| --- | ---: | ---: |"]
            out += [f"| {label} | {fmt(v['delta'])} | {fmt(v['covered_seconds'])} |" for label, v in sorted(labels.items())]
        out += ["", "| Resource | Observed max | Limit | At capacity samples | Over capacity samples |",
                "| --- | ---: | ---: | ---: | ---: |"]
        for name, b in p["bounds"].items():
            out.append(f"| {name} | {fmt(b['max'])} | {b['limit']} | {b['at_capacity_samples']} | {b['over_capacity_samples']} |")
    out += ["", "## Windows 1.0 checks (service restart, build binding, upgrade, uninstall)", ""]
    out += [f"- {name.replace('_', ' ')}: **{c['status']}** ({c['evidence']})"
            for name, c in report["windows_checks"].items()]
    out += ["", "## Interpretation", ""] + [f"- {s}" for s in report["limitations"]]
    if "screen" in report:  # after everything else, so the gate's lines are unchanged
        out += screen_markdown(report["screen"])
    return "\n".join(out) + "\n"


def dry_run_checks(root):
    """X-win-soak-limits: whether a Windows dry run shows that the 24 hours would give a verdict,
    as (name, passed, what was seen). It judges the tools and the setup, never Lodestar:
    memory growth and the uninstall can only come from the real run."""
    run = read_json(root / "run.json")
    settings = run.get("settings") if isinstance(run.get("settings"), dict) else {}
    if settings.get("rehearsal") is not True:
        raise ValueError("This isn't a dry run: cr0-soak.ps1 records one started with -DryRun")
    report, issues = analyze(root, screen=False), Counter()
    rows = load_rows(root, issues)
    measured = [r for r in rows if r["phase"] == "baseline"]
    good = [r for r in rows if usable(r)]
    found = report["issues"]
    out = []

    def add(name, passed, seen):
        out.append((name, bool(passed), seen))

    # The whole path was walked: startup, warm-up, the measured window, a published result.
    add("window", report["collector_completed_window"] and len(measured) >= 10
        and not found.get("finalization_incomplete") and not found.get("result_sample_count_mismatch"),
        f"{len(rows)} samples, {len(measured)} of them measured; stop reason {report['stop_reason'] or 'not recorded'}")
    unread = sum(1 for r in measured if not usable(r))
    bad_files = found.get("invalid_prom_snapshots", 0) + found.get("missing_prom_snapshots", 0)
    add("metrics", measured and not unread and not bad_files,
        f"{unread} measured samples without metrics, {bad_files} unreadable snapshots")
    # The limits: said by the build, those of Balanced, and never passed.
    last = (good[-1].get("build") or {}) if good else {}
    slots, by_preset = last.get("dht_lookup_slots_capacity"), last.get("preset_slots")
    if not slots or by_preset is None or "sample_backoff_escalate" not in last:
        add("limits_known", False, "the build doesn't say its lookup slots or its switches")
    else:
        limits = sample_limits(good[-1], report["intensity"])
        add("limits_known", True, f"{limits['peer_requests']} lookups, {limits['sample_frontier']} waiting nodes")
        # With the switch off every preset has the same slots, so only a wrong number shows.
        want = preset_slots(last, "balanced")
        add("balanced", slots == want, f"{slots:g} lookup slots; Balanced has {want}" if by_preset or slots != want else
            "can't be told from this build's metrics")
    over = {name: max(p["bounds"][name]["over_capacity_samples"] for p in report["phases"].values()) for name in BOUNDS}
    unseen = [name for name in BOUNDS if report["phases"]["baseline"]["bounds"][name]["max"] is None]
    add("under_limits", good and not any(over.values()) and not unseen,
        ", ".join([f"{n} over its limit" for n, c in over.items() if c] + [f"{n} not read" for n in unseen]) or "all five")
    # It crawls: a 24-hour run beside a crawler that does nothing would show flat memory.
    def rise(name):
        seen = [r["values"][name] for r in good if number(r["values"].get(name))]
        return seen[-1] - seen[0] if len(seen) > 1 else 0
    lookups, stored = rise("dht_lookups_completed_total"), rise("torrents")
    add("crawling", lookups > 0, f"{lookups:g} lookups ended, {stored:g} more torrents")
    own = [r for r in measured if number(r.get("private_bytes"))]
    peak = max((r["private_bytes"] for r in own), default=0) / 2**20
    add("memory_recorded", own and len(own) == len(measured), f"in {len(own)} of {len(measured)} measured samples, at most {peak:,.0f} MiB")
    disk = report["disk"]
    add("disk_recorded", disk and disk["minimum_free_bytes"] is not None and not disk["read_failure_observations"],
        "no disk readings" if not disk or disk["minimum_free_bytes"] is None else f"at least {disk['minimum_free_bytes'] / 2**30:,.0f} GiB free")
    for name in ("service_restart", "build_binding", "upgrade"):
        check = report["windows_checks"][name]
        add(name, check["status"] == "pass", check["evidence"])
    return out


def dry_run_text(checks):
    failed = [name for name, passed, _ in checks if not passed]
    out = [f"{'ok  ' if passed else 'FAIL'} {name}: {seen}" for name, passed, seen in checks]
    out += ["", "DRY RUN FAILED: " + ", ".join(failed) + ". Don't start the 24 hours." if failed else
            "DRY RUN PASSED. The 24 hours can start. This says nothing about Lodestar's memory yet."]
    return "\n".join(out) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path, help="Collector evidence directory (read only)")
    parser.add_argument("--format", choices=("markdown", "json"), default="markdown")
    parser.add_argument("--output", type=Path, help="New report path outside the evidence directory")
    parser.add_argument("--max-gap-seconds", type=float, default=90)
    parser.add_argument("--intensity", choices=sorted(OUTSTANDING_RPCS),
                        help="Preset whose outstanding-RPC cap applies (default: run.json settings)")
    parser.add_argument("--c-allocator", choices=C_ALLOCATORS,
                        help="Who serves C's malloc, for the memory attribution only "
                             "(default: from run.json's build_target; unknown without one)")
    parser.add_argument("--no-screen", action="store_true",
                        help="Leave out the early-warning screen (it never changes the gate)")
    parser.add_argument("--screen-thresholds", type=Path, default=SCREEN_THRESHOLDS,
                        help="The checked-in thresholds, for runs without a frozen copy")
    parser.add_argument("--dry-run", action="store_true",
                        help="Judge a run started with cr0-soak.ps1 -DryRun: one line per check, "
                             "exit status 1 if one failed")
    args = parser.parse_args()
    if not math.isfinite(args.max_gap_seconds) or args.max_gap_seconds <= 0:
        parser.error("--max-gap-seconds must be positive and finite")
    if args.output and args.output.resolve().is_relative_to(args.root.resolve()):
        parser.error("Report output must be outside the evidence directory")
    try:
        if args.dry_run:
            checks = dry_run_checks(args.root)
            print(dry_run_text(checks), end="")
            return 0 if all(passed for _, passed, _ in checks) else 1
        report = analyze(args.root, args.max_gap_seconds, intensity=args.intensity,
                         allocator=args.c_allocator, screen=not args.no_screen,
                         screen_current=args.screen_thresholds)
        rendered = (json.dumps(report, indent=2, allow_nan=False) + "\n"
                    if args.format == "json" else markdown(report))
        if args.output:
            with args.output.open("x", encoding="utf-8") as stream:
                stream.write(rendered)
        else:
            print(rendered, end="")
    except (OSError, ValueError) as error:
        print(f"Cannot analyze evidence: {error}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
