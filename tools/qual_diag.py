"""Read only: how every counter and gauge of the run moved, by quarter of the window.
Prints series names, their fixed labels and rounded numbers. Any label value that isn't a
plain lower-case word is left out, so no address, name or hash can appear."""
import re, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1] + "/docs/soak/tools")
import analyze_cr as a
root = Path(sys.argv[2]) / "run"
rows = [r for r in a.load_rows(root, "comb") if r["snap"]]
end = rows[-1]["e"]; start = end - 86400
def at(t): return min(rows, key=lambda r: abs(r["e"] - t))
marks = [at(start + h * 3600) for h in (0, 6, 12, 18, 24)]
word = re.compile(r"[a-z][a-z0-9_.+\-]{0,40}|[0-9.]{1,8}|\+Inf")
f = lambda v: "-" if v is None else f"{v:.4g}"
if sys.argv[3] == "hours":
    L = [("lookup_q", a.LEDGER["queries"], {"purpose": "peer_lookup"}), ("sample_q", "dht_sample_sent_total", {}), ("throttled", "dht_throttled_total", {}), ("q_out", "dht_queries_out_total", {}),
         ("stored", "metadata_new_verified_total", {"origin": "network"}), ("grants", "fetch_admission_grants_total", {}),
         ("attempts", "fetch_attempts_total", {})]
    print("hour W_s q y ended/s stored/min | slots_mean cap | per s:", *(n for n, _, _ in L), "| MiB private, fetch_in_use")
    for h in range(24):
        w = [r for r in rows if start + h * 3600 <= r["e"] <= start + (h + 1) * 3600 + 30]
        x, y = w[0], w[-1]; s = y["e"] - x["e"]; l = a.ledger(x, y)
        occ = [v for v in (a.get(r["snap"], a.LEDGER["occupied"]) for r in w) if v is not None]
        use = [v for v in (a.get(r["snap"], "fetch_admission_permits_in_use") for r in w) if v is not None]
        mem = [r["row"].get("private_bytes") for r in w if a.number(r["row"].get("private_bytes"))]
        print(h, f(l["W_seconds"]), f(l["q"]), f(l["y"]), f((l["lookups_ended"] or 0) / s), f((l["stored"] or 0) / s * 60), "|",
              f(sum(occ) / len(occ)) if occ else "-", f(a.get(y["snap"], a.LEDGER["cap"])), "|",
              *(f(None if (d := a.optional_delta(x, y, n, **k)) is None else d / s) for _, n, k in L), "|",
              f(sum(mem) / len(mem) / 1048576) if mem else "-", f(sum(use) / len(use)) if use else "-")
else:
    snaps = [m["snap"] for m in marks]
    for name in sorted(snaps[-1]):
        if name.endswith("_bucket"): continue
        for key in sorted(snaps[-1][name]):
            if not all(word.fullmatch(v) for _, v in key): continue
            v = [s.get(name, {}).get(key) for s in snaps]
            if not any(v): continue
            lab = ",".join(v2 for _, v2 in key)
            if re.search(r"_(total|sum|count)$", name):
                d = [None if x is None or y is None else y - x for x, y in zip(v, v[1:])]
                if not any(d): continue
                print("+", name, lab, *map(f, d))
            else:
                print("=", name, lab, *map(f, v))
